//! herder-tower: a voice control tower for Herdr.
//!
//! `tower up` starts two Herdr terminals: `tower-voice` (this program's
//! daemon: Whisper ears, Kokoro mouth, a radar on every session) and `tower`
//! (a Claude Code or Codex session that steers the others through `hc`).
//! The daemon then starts a `tower-<space>` beside them for each open space
//! (see `brains`).

// GPUI comes through GPUI Kit; its macros expect the crate to be called `gpui`.
extern crate gpui_kit as gpui;

mod accounts;
mod acts;
mod agenda;
mod answers;
mod asked_back;
mod active;
mod activity;
mod behaviors;
mod briefs;
mod brain;
mod brains;
mod browsers;
mod calls;
mod progress;
mod reach;
mod relay;
mod save;
mod scoring;
mod chat;
mod choices;
mod claude_code;
mod command;
mod config;
mod covered;
mod daemon;
mod decisions;
mod deploys;
mod describe;
mod disk;
mod dispatch;
mod failover;
mod gist;
mod goals;
mod draft;
mod drive;
mod findings;
mod fixes;
mod hc;
mod history;
mod home;
mod hooks;
mod impact;
mod into_dev;
mod install;
mod introduce;
mod launch;
mod links;
mod mcps;
mod merged;
mod merges;
mod memory;
mod missions;
mod names;
mod orb;
mod orders;
mod peers;
mod phone;
mod plan_findings;
mod plans;
mod protocol;
mod projects;
mod releases;
mod reopen;
mod pressed;
mod prs;
mod prscore;
mod questions;
mod reviews;
mod running;
mod screenshots;
mod selftest;
mod setups;
mod shell;
mod space_drafts;
mod spaces;
mod split;
mod stakes;
mod standing;
mod tell;
mod text;
mod unsent;
mod usage;
mod ticket;
mod worktrees;
mod youtrack;
mod backfill;

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

use protocol::Request;

#[derive(Parser)]
#[command(
    name = "tower",
    version,
    about = "A voice control tower for Herdr: talk to every Claude Code and Codex session on every machine."
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Start the voice and the brain (Claude Code by default).
    Up {
        /// claude or codex (default: config.toml's `brain`).
        #[arg(long)]
        brain: Option<String>,
        /// Only the voice; no brain.
        #[arg(long)]
        no_brain: bool,
        /// Show the brain in a tab of the Herdr window.
        #[arg(long)]
        show: bool,
        /// Don't start the orb.
        #[arg(long)]
        no_orb: bool,
    },
    /// Stop the voice and the brains (the main one, and each space's own).
    Down {
        /// Leave the brains running.
        #[arg(long)]
        keep_brain: bool,
    },
    /// Stop and start the voice (after a config change). The brains keep running, and the new
    /// voice finds them again. `--brain`: restart the brains too (each starts a new conversation).
    Restart {
        /// The brains too: the main one, and each space's own.
        #[arg(long)]
        brain: bool,
    },
    /// The model the tower's brains run on (the main one, and each space's own), and their effort:
    /// `tower model` (the setting, what each running brain was started with, whether a restart is
    /// needed), `tower model claude-fable-5-2 --effort high`, `tower model --effort xhigh`. Models:
    /// claude-fable-5-2, claude-opus-5-6, claude-opus-5-5 (the default, at high effort),
    /// claude-sonnet-5-5, claude-haiku-5-5, or any name the program takes. Kept in config.toml
    /// (`[brains]`); a change applies when a brain starts. `--restart` restarts the brains now.
    /// The sessions the tower opens have their own: `tower session-model`.
    Model {
        /// The model.
        model: Option<String>,
        /// low | medium | high | xhigh | max
        #[arg(long)]
        effort: Option<String>,
        /// Restart the brains now, so they start on it (each starts a new conversation).
        #[arg(long)]
        restart: bool,
        #[arg(long)]
        json: bool,
    },
    /// Send a session an instruction now if it's free, or queue it until it stops working
    /// (delivered in order, kept across restarts). `tower queue list`, `tower queue cancel <id>`.
    Queue {
        /// <session> "<instruction>", or list, or cancel <id>.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        args: Vec<String>,
    },
    /// Hand out a request with several tasks: each to the session in its project's folder, or a
    /// new one, each watched, `after` for one that waits for another:
    /// `tower dispatch --json '{"tasks":[{"id":"a","project":"~/w/api","instruction":"…"},{"id":"b","project":"~/w/web","instruction":"…","after":["a"]}]}'`
    Dispatch {
        /// The plan (tasks: id, title, project, instruction, after, session, name, space, account, on, isolate).
        #[arg(long)]
        json: String,
        /// Only say where each task would go.
        #[arg(long)]
        dry_run: bool,
        /// Open its new sessions though the disk has little room left (`[disk]`): only when the
        /// user asked for them.
        #[arg(long)]
        force: bool,
    },
    /// The agenda ledger: every request of the user's and the tasks handed out for it, until each
    /// is verified or dropped. `tower agenda` (open ones), `tasks` (what's unfinished), `show <id>`,
    /// `new "<the user's words>"`, `close <id> [--force]`, `abandon <id|task>`, `verify <task>`,
    /// `fail <task> "<why>"`, `requeue <task> [<session>]`, `move <task> <agenda|new>` (a task that
    /// landed in the wrong request goes to another, or to one of its own), `forget <id>` (takes a
    /// finished one out of the ledger, as if it never was: a test, a mistake).
    Agenda {
        /// list | tasks | show | new | close | abandon | verify | fail | requeue | move | forget
        #[arg(default_value = "list")]
        action: String,
        /// The agenda or task (`a3`, `a3.2`), then words (why, a note) or, for requeue, a session.
        args: Vec<String>,
        /// list: closed and done ones too.
        #[arg(long)]
        all: bool,
        /// close: abandon what's unfinished and close it anyway.
        #[arg(long)]
        force: bool,
        /// new: a few words for it.
        #[arg(long)]
        title: Option<String>,
        /// new: the spaces it's about.
        #[arg(long)]
        space: Vec<String>,
    },
    /// What a restart of the Mac (or of Herdr) closed, and putting it back: each session resumes its
    /// own conversation where it was (its own terminal when Herdr kept it as a shell, else a new tab
    /// of its space, else the space made again). The tower offers it on a card once Herdr is back.
    /// No action: what is waiting. `go [<space>…]`: reopen them all, or those spaces' (`--dry-run`:
    /// only say how). `forget [<space>…]`: let them go.
    Reopen {
        /// list, go or forget.
        action: Option<String>,
        /// The spaces (their names).
        spaces: Vec<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        json: bool,
    },
    /// A job this session runs in the background beyond its turn (a training run, a long script),
    /// said to the tower so it shows the session as running a job, not done, and tells when it ends:
    /// `start '<what>' [--pid <pid>]` (with a pid it ends by itself when that process does),
    /// `progress ['<how far>']`, `end`; `wait '<job>' --until '<what>' [--for <minutes>]` (no stuck check
    /// until then; `--session <address>` for another session's job). Background shells are seen without it; this is for jobs the
    /// tower can't see (another machine, a process started some other way). `look <session>`: what
    /// the tower sees running under a session now (it reads only).
    JobRunning {
        /// start, progress, end, wait or look.
        action: String,
        /// What the job is (start), how far it is (progress), which job (wait: its task id, pid or words), a session (look).
        what: Option<String>,
        /// Its process.
        #[arg(long)]
        pid: Option<u32>,
        /// wait: what the job waits for (no stuck check meanwhile).
        #[arg(long)]
        until: Option<String>,
        /// wait: for at most this many minutes (default 360).
        #[arg(long = "for")]
        minutes: Option<u64>,
        /// The session the job is in (else this terminal's): for a tower speaking of another session's job.
        #[arg(long)]
        session: Option<String>,
    },
    /// A Claude account at its usage limit, and the work moved off it: each session or tower that hits
    /// its account's limit is resumed on the next account with usage (the default first), in its own
    /// terminal, with its conversation and what it was doing. No action: what is out, what moved, what
    /// waits. `move <session> [--to <account>]`: move one now. `clear`: forget what is out and what waits.
    Failover {
        /// status, move or clear.
        action: Option<String>,
        /// The session to move (its address or name).
        target: Option<String>,
        /// Where to move it (else the next account with usage).
        #[arg(long)]
        to: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Introduce the Claude sessions of a Herdr space to each other (the tower does it by itself when
    /// one joins a space with others; `[sessions] introduce = false` turns that off). No space: each
    /// space's Claude sessions and when they were introduced. `<space> --dry-run`: the messages it
    /// would send. `<space>`: send them again now (queued: each session gets it once it's free).
    Introduce {
        /// The space (its name or a part of it).
        space: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// How a session's turn is going. `progress <session> [question]`: asked of the session itself
    /// without interrupting it (a working Claude Code session gets the question as its /btw side
    /// question, and the tower reads the answer off its screen); any other session is answered from its
    /// transcript. No session: every working session's progress line (step N of M, the call at work,
    /// time in, last update). The brain asks this when the user asks how something is going.
    Progress {
        /// The session (its address or name).
        session: Option<String>,
        /// What to ask (default: how it is going, what is done, what is left).
        question: Vec<String>,
        /// Who asks: user (default), brain or phone.
        #[arg(long, default_value = "")]
        by: String,
        #[arg(long)]
        json: bool,
    },
    /// What every agent session's hooks told the tower: its terminal, session id, prompt, last answer.
    Sessions {
        /// One terminal.
        terminal: Option<String>,
    },
    /// The agent hooks that let the tower see every Claude Code and Codex session: install, remove or status.
    Hooks {
        #[arg(default_value = "status")]
        action: String,
    },
    /// Mute the tower: nothing is said on the Mac or the phones (text and chat go on). Kept across restarts.
    Mute {
        /// on, off, toggle or status (default).
        #[arg(default_value = "status")]
        action: String,
    },
    /// Play everything the tower says on this Mac, never on a phone (`on`), or
    /// let paired phones play it as they route it (`off`, the default). Kept across restarts.
    MacVoice {
        /// on, off, toggle or status (default).
        #[arg(default_value = "status")]
        action: String,
    },
    /// Whether the tower merges PRs into dev itself (`[prs] auto_merge`, off until you
    /// say so): each whose reviewer agrees and whose CI passes. Yours stay a database migration,
    /// secrets, money, deleting data, a real infrastructure or deploy change, a real auth or
    /// security change, a confirmed break for someone else's code, one you hold (`tower pr hold`),
    /// one with a check that failed or could have run and didn't, and every merge into main or prod.
    /// `on` takes your word; `off` is anyone's.
    Automerge {
        /// on, off or status (default).
        #[arg(default_value = "status")]
        action: String,
    },
    /// The tower drives each space with a goal until it is met (off until you switch it on): when every session there has
    /// stopped short of what counts as done, the space's own tower is asked for the next step.
    /// `on`, `off`, `status [<space>]` (default: how each space stands, and why). `stop <space>
    /// "<your words>"` and `go <space>` are yours, for one space. Its tower's answers: `met <space>
    /// <number> "<evidence>"` (that done-when is shown), `done <space> "<one line>"` (the goal is
    /// met: every done-when has its evidence), `wait <space>` (all that is left waits for you).
    Drive {
        #[arg(default_value = "status")]
        action: String,
        space: Option<String>,
        text: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// Dev deploys: the tower starts them, and adds the deploy label to PRs into dev, without asking
    /// (production, and a deploy that carries a database migration, stay yours). `wait` makes them
    /// yours again until `go`: in one space, or everywhere.
    Deploys {
        /// status (default), wait or go.
        #[arg(default_value = "status")]
        action: String,
        /// With wait: your words, shown on the cards it leads to ("not until the import is merged").
        #[arg(trailing_var_arg = true)]
        words: Vec<String>,
        /// Only in this space (without it: everywhere).
        #[arg(long)]
        space: Option<String>,
    },
    /// YouTrack tickets for the PRs sessions open in the `[youtrack] github_owners` repos (eyzhub):
    /// `status` (default), `on`, `off`, `set url|project|type|owners|link-pr <value>`, `token`
    /// (keeps your API token in the Keychain: typed at its prompt, or piped in; never shown),
    /// `token clear`, `check` (asks YouTrack who the token is and whether the projects are there),
    /// `now` (makes the tickets due now), `try <PR> [--no-link]` (one PR's ticket now, on or off;
    /// `set project-for <repo> <PROJECT>` gives a repo its own project) and `backfill <plan.json> [--apply|--verify]` (tickets, under epics, for the PRs a plan lists, merged ones too: a dry run unless --apply; --verify reads them back) and `remove <ID>` (deletes a ticket the tower made, and
    /// its comment on the PR; from a shell only).
    Youtrack {
        #[arg(default_value = "status")]
        action: String,
        /// What `set` sets and to what, `try`'s PR (and `--no-link`), `remove`'s ticket id, or `token clear`.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Risk and confidence: when the tower answers a session's question for you. Low risk is answered
    /// from confidence `low`, medium from `medium`, high never (and the escalate list never).
    /// No action: the thresholds, what your answers taught it per kind of question, and what it
    /// answered for you lately. `preset fewer|balanced|careful`, `set --low 0.6 --medium 0.85`,
    /// `learn on|off`, `answered` (what it answered for you, and why). `[scoring]` in config.toml.
    Scoring {
        /// show (default), preset, set, learn or answered.
        #[arg(default_value = "show")]
        action: String,
        /// The preset (fewer, balanced, careful), or on/off for learn.
        value: Option<String>,
        #[arg(long)]
        low: Option<f64>,
        #[arg(long)]
        medium: Option<f64>,
        #[arg(long)]
        json: bool,
    },
    /// Whether the Claude sessions the tower starts keep a task list (on by default): with it, a
    /// session's progress shows as step N of M (Claude Code gives current models its TaskCreate and
    /// TaskUpdate tools only with CLAUDE_CODE_ENABLE_TODO_TOOLS=1). For sessions started from now on.
    /// `[sessions] todo_tools` in config.toml.
    TodoTools {
        /// on, off or status (default).
        #[arg(default_value = "status")]
        action: String,
    },
    /// The model and effort the Claude sessions the tower opens start on: `tower start`, `tower
    /// launch`, `tower dispatch`, reviewers, bug spaces' sessions and the planner (`claude --model
    /// <model> --effort <level>`). `tower session-model` (the setting), `tower session-model "Opus 5.6"
    /// --effort xhigh`; the default is claude-opus-5-6 at xhigh. `default` leaves it to the account.
    /// For sessions started from now on: one that runs keeps its own, and no account's default changes.
    /// `--model` and `--effort` on `tower start` and `tower launch` win. The towers' own: `tower model`.
    /// `[sessions] model` and `effort` in config.toml.
    SessionModel {
        /// A model, or default (the account's own).
        model: Option<String>,
        /// low | medium | high | xhigh | max, or default (the account's own).
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// The model the Claude sessions the tower opens ask for advice, as `/advisor <model>` sets it
    /// (fable by default): `claude --advisor <model>` for each session it starts, and for each it
    /// resumes or moves to another account that has none of its own. For sessions started from now on.
    /// `[sessions] advisor` in config.toml. Claude Code turns its advisor off on 5 January 2027:
    /// from then on sessions start without it.
    Advisor {
        /// A model (fable, opus, …), off, or status (default).
        #[arg(default_value = "status")]
        model: String,
    },
    /// Where each space's changes stand, repo by repo: each PR open, merged into dev, on dev
    /// (deployed) or on prod, with when, and each release to prod with what it carried. From
    /// GitHub, never from what sessions say. `tower releases [<space>]` (JSON when piped).
    Releases {
        /// A space (a part of its name is enough).
        space: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Who outside depends on what a PR changes (callers in other repos, readers of an API field,
    /// …), as the tower found it: `tower impact <pr>`. Compiling, type-checking or running the
    /// dependents' tests shows more: anyone reports a break with `tower impact <pr> breaks "<what
    /// breaks, and who uses it: repo, file, function>"`, and only the PR's reviewer that there is
    /// none, with `tower impact <pr> clean "<what you compiled or ran>"`. A break makes it a breaking change, for the user to review;
    /// a clean check made at the PR's head clears what the search by name found (a break
    /// reported stands), and the answer says why one can't.
    /// A bug found off its space's goal, spun out to a space of its own (a space's tower runs
    /// it when a session reports one): `tower finding report --from <session> --title "<what is
    /// wrong>" --what "<what was found>" [--repo <folder>] [--place <file:lines>]… [--repro
    /// "<how>"] [--evidence "<what shows it>"] [--off-goal] [--not-same <id>]… [--new] [--dry-run]` judges it against
    /// the space's goal and files it once (the same bug found again is told where it went;
    /// `--not-same f102`: it isn't that one, whatever it shares with it); then publish its
    /// write-up as an artifact and `tower finding published <id> --url <link>` opens its space
    /// and tells the session that found it and the user. While as many bug spaces work as
    /// `[findings] max_open_spaces` allows, it waits in line instead, with no space and no tower,
    /// and opens when one closes, goes quiet or ready: `tower finding queue` (or `tower findings`)
    /// lists the line, `bump <id>` puts one first, `drop <id>` takes it out, `next` opens the first
    /// when there is room, `pause` holds the whole line (no bug space opens by itself, those at work
    /// go on) until `play`, `cap [<n>] [--sessions <n>]` sets the caps. `tower finding list|show <id>`.
    /// Claude Code updates, read for what the tower reads. When the newest installed Claude Code
    /// changes, the daemon matches its changelog lines (since the last version read) and the text
    /// new in its binary against what the tower parses (hook events and fields, dialog footers,
    /// usage-limit wording, launch flags, transcript fields, /btw, the status line's rate_limits),
    /// and raises one card per version when anything matches: "Look into it" files a finding in
    /// the tower's own repo, "Dismiss" does nothing. `status` (default): what was handled;
    /// `changes [--since <version>] [--to <version>] [--changelog <file>] [--json]`: the matches
    /// for a range, printed, no card (`--changelog`: a copy of the changelog instead of fetching it).
    ClaudeCode {
        #[arg(default_value = "status")]
        action: String,
        /// From after this version (default: the installed one before `--to`).
        #[arg(long)]
        since: Option<String>,
        /// Up to this version (default: the newest installed).
        #[arg(long)]
        to: Option<String>,
        /// The changelog from this file (markdown), not fetched.
        #[arg(long)]
        changelog: Option<std::path::PathBuf>,
        #[arg(long)]
        json: bool,
    },
    #[command(visible_alias = "findings")]
    Finding {
        /// report, published, list, show, queue (the default: what waits
        /// for a space, and the room), next, bump, drop, pause, play or cap.
        action: Option<String>,
        /// The finding (published, show, bump, drop): f1; for cap, the most
        /// bug spaces at work at once (0: no cap).
        id: Option<String>,
        /// The session that found it (its address).
        #[arg(long)]
        from: Option<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        what: Option<String>,
        /// The repo's folder (default: the session's).
        #[arg(long)]
        repo: Option<String>,
        /// A file and its lines: src/auth.rs:120-140 (again for more).
        #[arg(long = "place")]
        places: Vec<String>,
        #[arg(long)]
        repro: Option<String>,
        #[arg(long)]
        evidence: Option<String>,
        /// The artifact's link (published).
        #[arg(long)]
        url: Option<String>,
        /// Judged off its space's goal by the tower, whatever words it shares with it.
        #[arg(long)]
        off_goal: bool,
        /// Not this finding, though alike (f102; again for more): judged another bug, filed new.
        #[arg(long = "not-same")]
        not_same: Vec<String>,
        /// Not any finding there is: filed new.
        #[arg(long)]
        new: bool,
        /// What it would be filed as (new, or again as which finding), changing nothing.
        #[arg(long)]
        dry_run: bool,
        /// cap: at most this many Claude processes for bug work: the bug spaces' sessions, reviewers and
        /// own towers, each space counted as at least 3 (default 12; 0: no such cap).
        #[arg(long)]
        bug_sessions: Option<u64>,
        /// cap: no bug space opens while this many sessions are live on this Mac, the towers' included (0: no such cap).
        #[arg(long)]
        sessions: Option<u64>,
        /// cap: nothing new starts for bug work while macOS reports memory pressure this bad: warning (default), critical, off.
        #[arg(long)]
        memory: Option<String>,
        /// cap: nor while less than this share of the RAM is free, in percent (default 15; 0: no such floor).
        #[arg(long)]
        free_percent: Option<u64>,
        /// cap: nor while this many GB of swap are in use and under twice --free-percent is free (default 8; 0: no such cap).
        #[arg(long)]
        swap_gb: Option<u64>,
        #[arg(long)]
        json: bool,
    },
    Impact {
        /// The PR: owner/repo#12, its link, or #12.
        pr: String,
        /// breaks or clean.
        verdict: Option<String>,
        /// What breaks and who uses it, or what was compiled or run.
        text: Vec<String>,
        #[arg(long)]
        json: bool,
    },
    /// About your PR the tower follows: `tower pr cant-fix <pr> "<why>"` when you were asked to
    /// resolve its conflicts with its base (or bring it up to date) and can't. It then goes to
    /// the user, with your words. `tower pr resolve <pr>` (the user's "Resolve conflicts"): its
    /// session is asked to merge the latest base in, resolve, re-run its checks and push.
    /// `tower pr track <pr> [--session <address>] [--space <space>]`: a PR the tower didn't see
    /// opened (opened through GitHub's API or a web page) becomes that session's (yours when
    /// none is given), in its space: its chip, its review, its release line, and once reviewed
    /// its merge card (one merged already: its release line only). One that another session has,
    /// which is still there, stays with it, unless you or its space's tower say so. A PR is its key
    /// (owner/repo#12), its link, or #12 (in the session's repo).
    /// `tower pr hold <pr> ["<your words>"]`: its merge waits for you until `tower pr go <pr>`.
    Pr {
        /// cant-fix, resolve, track, hold or go.
        action: String,
        /// The PR: owner/repo#12, its link, or #12.
        pr: String,
        /// Why it can't be resolved.
        why: Vec<String>,
        /// track: the session that opened it (its address, as `t12`); you when not given.
        #[arg(long)]
        session: Option<String>,
        /// track: the space it is in; the session's own when not given.
        #[arg(long)]
        space: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Report one of the planned checks of your PR (its plan lists them: what it shows, how, the
    /// evidence): `tower validate <pr> <check> passed|failed|not-run --evidence "<test output, a
    /// screenshot's path, a log, or why it wasn't run>"`. `tower validate <pr>` shows its checks.
    /// Only the PR's own session or its reviewer reports one.
    /// A check only dev can show, once the PR is merged and deployed there: `after-merge`, with why;
    /// it doesn't hold the merge, and the tower asks for it once dev has the PR. Any other that
    /// didn't pass leaves the merge to the user.
    /// A PR is its key (owner/repo#12), its link, or #12 (yours). A PR that took the wrong one of its plan's
    /// predicted PRs says which it is: `tower validate <pr> --predicted p3:2`.
    Validate {
        /// The PR: owner/repo#12, its link, or #12.
        pr: String,
        /// The check's id (c1, c2, …).
        check: Option<String>,
        /// passed, failed, not-run or after-merge.
        status: Option<String>,
        /// What shows it: the test output, a screenshot's path, a log, or why it wasn't run.
        #[arg(long)]
        evidence: Option<String>,
        /// The plan's predicted PR it is (`p3:2`): it takes that one's checks, and lets go of the
        /// one it had. One another PR has already is refused.
        #[arg(long)]
        predicted: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// What the tower is doing.
    Status,
    /// Every agent on every machine (JSON when piped).
    Agents {
        /// Plain programs and shells too.
        #[arg(long)]
        all: bool,
    },
    /// Start a Claude Code session on a Claude account, with its first task,
    /// and watch it: `tower start --name fix-login --cwd ~/w/app "look at the login bug"`.
    Start {
        /// One of the claude-accounts mod's accounts (`tower accounts`); default: the first it lists.
        #[arg(long)]
        account: Option<String>,
        /// The session's name (a-z 0-9 - _), unique among live terminals.
        #[arg(long)]
        name: String,
        /// Its working folder, or a project's name ("sandbox"): a folder that
        /// doesn't exist is matched to the best project folder, and the answer
        /// says which (default: here; with --on, that machine's home).
        #[arg(long)]
        cwd: Option<String>,
        /// Another machine (`hc machine ls`).
        #[arg(long)]
        on: Option<String>,
        /// The Herdr space to put it in, by its name or a part of it; made when
        /// none has that name (default: the space of who runs it: a space's tower's own,
        /// a session's own, the one the main tower's request names; else a new tab in
        /// the space the window shows).
        #[arg(long)]
        space: Option<String>,
        /// The user asked for a new space: --space is its name, made unless a
        /// space has exactly that name (a space it's only part of doesn't count).
        #[arg(long)]
        new_space: bool,
        /// Don't watch it (by default you get a [watch] message when it stops working).
        #[arg(long)]
        no_watch: bool,
        /// The agenda its task belongs to (`a3`; default: the user's latest request's).
        #[arg(long)]
        agenda: Option<String>,
        /// Its task's title in the agenda.
        #[arg(long, hide = true)]
        title: Option<String>,
        /// Its task's id in a dispatch plan.
        #[arg(long, hide = true)]
        plan_id: Option<String>,
        /// The plan stage its task belongs to (`p1/s2`).
        #[arg(long, hide = true)]
        plan_stage: Option<String>,
        /// Not into the ledger: a queued start stands for it already.
        #[arg(long, hide = true)]
        no_track: bool,
        /// Work in the folder itself, not in the space's worktree of it (a session opened for a
        /// space with a goal that isn't standing gets a git worktree and a dev port of its own
        /// otherwise; a space with no goal never does).
        #[arg(long)]
        no_worktree: bool,
        /// Not kept as an act of its own: `tower launch` keeps one for the whole space.
        #[arg(long, hide = true)]
        no_act: bool,
        /// Start it though the disk has little room left (`[disk]`), or in a bug space that has no
        /// room for it now (`[findings]`: bug work's process cap, or memory too tight): by default
        /// it isn't started, and says why.
        #[arg(long)]
        force: bool,
        /// An MCP server its task needs (Figma, Sentry, YouTrack, or a server's own name; repeat it, or
        /// separate several with commas): it starts on an account that has it connected, and says which
        /// and why, or that none has it. The services the task's words name count too. `--account` wins.
        #[arg(long = "needs-mcp", value_name = "NAME")]
        needs_mcp: Vec<String>,
        /// The model it starts on, instead of the sessions' setting (`tower session-model`): Opus 5.6,
        /// claude-fable-5-2, … (`default`: its account's own).
        #[arg(long)]
        model: Option<String>,
        /// Its effort, likewise: low | medium | high | xhigh | max.
        #[arg(long)]
        effort: Option<String>,
        /// Its first task.
        task: Vec<String>,
    },
    /// Open a space for a goal, in one go: `tower launch "Fix the login redirect"`. It names the
    /// space from the goal, makes it, opens a session per repo (those the goal's first line names,
    /// else a project's: `tower setups`) on its account, each in its own git worktree with a dev
    /// port, sets the goal (the ticket's title) and hands the whole text out as the first request.
    /// It asks nothing, and prints what it assumed. `--dry-run`: only the plan. `--draft`: the
    /// tower's brain reads the ticket and drafts the space (repos, name, goal, done-when) for you
    /// to confirm; `--repo`, `--title` and `--done-when` launch exactly what was confirmed.
    Launch {
        /// The goal, in a sentence, or a whole ticket.
        #[arg(required = true)]
        goal: Vec<String>,
        /// The project to open it with (default: the only one, else the first). With
        /// `--draft`: the project its repos come from. With `--repo`: the project it is for.
        #[arg(long)]
        setup: Option<String>,
        /// The space's name (default: the goal's first two words that carry meaning, made unique).
        #[arg(long)]
        name: Option<String>,
        /// Open it though the disk has little room left (`[disk]`): only when the user asked for it.
        #[arg(long)]
        force: bool,
        /// Print the plan and do nothing.
        #[arg(long)]
        dry_run: bool,
        /// Have the tower's brain read the ticket and draft the space, and print the draft
        /// (as `--dry-run` does its plan). Nothing is opened.
        #[arg(long, conflicts_with_all = ["repo", "title", "done_when", "dry_run"])]
        draft: bool,
        /// With `--draft`: what to change about the draft `--prior` holds, in words.
        #[arg(long, requires = "draft")]
        adjust: Option<String>,
        /// With `--draft`: the draft before (its JSON, as `--draft --json` printed it).
        #[arg(long, requires = "draft")]
        prior: Option<String>,
        /// Open a session in this folder (once per repo), and in no other.
        #[arg(long)]
        repo: Vec<String>,
        /// The space's goal, in a line (default: the ticket's title).
        #[arg(long)]
        title: Option<String>,
        /// What counts as done (default: the ticket's acceptance criteria, if it has any).
        #[arg(long)]
        done_when: Option<String>,
        /// The Claude account its sessions run on (default: the project's, else the default one).
        #[arg(long)]
        account: Option<String>,
        /// The plan it was planned with (`tower plan`, `p3`): each session's first instruction
        /// carries the plan's link and its part of the plan, and the plan is closed.
        #[arg(long, conflicts_with = "draft")]
        plan: Option<String>,
        /// Each PR its sessions open gets a reviewer session, for critical issues only (the default).
        #[arg(long, conflicts_with_all = ["no_review", "draft"])]
        review: bool,
        /// Its PRs get no reviewer.
        #[arg(long, conflicts_with = "draft")]
        no_review: bool,
        /// The conversation that made the space (the full window's New space: the ticket, the
        /// drafts, the changes asked for, the planner's answers), as a JSON file of
        /// `[{"who": "you"|"tower"|"planner", "text": "…", "at": <ms>}]`: once the space is
        /// launched it is kept in the history as the space's own, how it was created.
        #[arg(long, conflicts_with_all = ["draft", "dry_run"])]
        story_file: Option<String>,
        /// An MCP server the work needs (Figma, Sentry, YouTrack, or a server's own name; repeat it or
        /// separate with commas): its sessions open on an account that has it connected (`--account`
        /// wins; the setup's is kept when it has it), and the receipt says which and why, or that none
        /// has it. The services the goal's words name count too.
        #[arg(long = "needs-mcp", value_name = "NAME", conflicts_with = "draft")]
        needs_mcp: Vec<String>,
        /// The model its sessions start on, instead of the sessions' setting (`tower session-model`).
        #[arg(long)]
        model: Option<String>,
        /// Their effort, likewise: low | medium | high | xhigh | max.
        #[arg(long)]
        effort: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// A space's plan before it is launched: the tower's planner (a Claude Code terminal of the
    /// tower's, `tower-planner-p7`) writes the full plan of a draft, publishes it as an Artifact on
    /// your claude.ai account (an HTML page or a whiteboard) and talks it over with you.
    /// `tower plan new --form page|whiteboard --draft '<draft JSON>' --ticket-file <file>`,
    /// `say <id> "<words>" [--as user|planner]` (yours is queued to the planner; the planner's
    /// is its answer), `draft <id> --json-file <file>` (the planner's revised draft),
    /// `published <id> --url <link>`, `failed <id> "<why>"`, `show [<id>] [--json]`,
    /// `close [<id>]` (its planner ends), `list`.
    Plan {
        /// new | say | draft | published | failed | show | close | list, its id and flags.
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// The projects (setups) `tower launch` opens a space with: a name, a Claude account, what it
    /// is, and the repos that get a session each with what each is in it (`[[setups]]` in
    /// config.toml). The first is the default.
    Setups {
        #[arg(long)]
        json: bool,
    },
    /// `tower setup add "<name>" --account <account> [--about "<what it is>"] --repo
    /// "<folder>=<its role>" [--repo …]` (the same name again changes it; `--was "<old name>"`
    /// renames one in its place), `tower setup remove "<name>"`.
    Setup {
        /// add | remove
        action: String,
        /// The project's name.
        name: Vec<String>,
        /// add: the Claude account its sessions run on (`tower accounts`; default: the first).
        #[arg(long)]
        account: Option<String>,
        /// add: what the project is, in a line.
        #[arg(long)]
        about: Option<String>,
        /// add: a repo's folder (or a project folder's name), with what it is in the project after
        /// a `=` (or ` — `): `--repo "~/Work/eyz/eyzflow=the web app"`. Once per repo.
        #[arg(long)]
        repo: Vec<String>,
        /// add: the project's name before, to rename it in its place.
        #[arg(long)]
        was: Option<String>,
    },
    /// Where we are, in a few sentences: each open space's brief (its goal and stage, what is done,
    /// in progress and by whom, next, waiting for the user, risks), or one space's with its
    /// sessions' (what each was asked, did, does now, next, is stuck on), or one session's:
    /// `tower brief [<space>|<session>] [--history]`. JSON when piped.
    Brief {
        /// A space's name (or part of it), or a session's address or name; none: every space.
        what: Vec<String>,
        /// Also how each brief read before (its last versions).
        #[arg(long)]
        history: bool,
        #[arg(long)]
        json: bool,
    },
    /// Every space as a mission: its goal and state (open, quiet, ready to close), what needs you
    /// there, its sessions (with worktree and port) and its requests. JSON when piped.
    Missions {
        #[arg(long)]
        json: bool,
    },
    /// The folder a project's name means ("sandbox project", "mediaroom"): the
    /// best match under ~/Work (and one level below), and what else came close.
    Project {
        /// The name as the user said it.
        name: Vec<String>,
    },
    /// The Claude accounts the claude-accounts mod (`cca`) knows; the first is the default. `--usage`:
    /// each account's 5-hour and 7-day usage (as cca recorded it) and whether the tower found it out of
    /// usage, then every tower and session by space with the account it runs on, and those the failover moved.
    /// `tower accounts browser [<account> [<browser>]]`: the browser each account's links open in (its
    /// sessions' Artifacts and sign-in pages, and the links the tower opens of it): brave, chrome, safari,
    /// firefox, arc, edge, an app's name, or system (the Mac's default). Each account's MCP servers are
    /// listed under it (its claude.ai connectors, its plugins' servers, its local ones: connected, needing
    /// sign-in or failing, as `claude mcp list` under that account said); `tower accounts mcp [<account>]`:
    /// every server with its URL or command; `--refresh`: read them again now.
    Accounts {
        /// `browser [<account> [<browser>]]`, or `mcp [<account>]`.
        words: Vec<String>,
        /// Another machine's accounts.
        #[arg(long)]
        on: Option<String>,
        /// Usage, and who runs on which account.
        #[arg(long)]
        usage: bool,
        /// Read every account's MCP servers again now (`claude mcp list` under each), not what was read last.
        #[arg(long)]
        refresh: bool,
        /// As JSON (also when not printed to a terminal).
        #[arg(long)]
        json: bool,
    },
    /// The phone API for the Android app (docs/mobile-api.md): enable, disable, pair, devices, network [name "<name>"], rename <id> "<name>", route <id> phone|mac, revoke <id|all>.
    Phone {
        /// enable | disable | pair | devices | network | rename | route | revoke
        #[arg(default_value = "devices")]
        action: String,
        /// revoke: a device id (`tower phone devices`), or `all`. route, rename: a device id. network: `name`.
        id: Option<String>,
        /// route: `phone` (replies to what it sends are heard on the phone only) or `mac`. rename, network name: the name.
        value: Option<String>,
        /// pair: print the pairing details as JSON (for the orb).
        #[arg(long)]
        json: bool,
    },
    /// Open a web link on this Mac in the browser of the Claude account it is of: an Artifact in the
    /// account that published it (as the tower noted it), else the account of `--session`, else
    /// `--account`, else the default account's browser.
    Open {
        url: String,
        /// The session (terminal address) the link came with.
        #[arg(long)]
        session: Option<String>,
        /// The account to open it as.
        #[arg(long)]
        account: Option<String>,
    },
    /// Show a visual result in the tower (the panel, the phone): `tower screenshot shot.png --caption "the new login page"`.
    Screenshot {
        /// One or more images (PNG, JPEG, WebP, GIF; 15 MB each at most).
        #[arg(required = true)]
        images: Vec<PathBuf>,
        /// The session it's from (default: the terminal this runs in).
        #[arg(long)]
        session: Option<String>,
        /// What it shows.
        #[arg(long)]
        caption: Option<String>,
    },
    /// The latest screenshots sessions sent (JSON when piped).
    Screenshots {
        #[arg(long, default_value_t = 10)]
        last: usize,
        #[arg(long)]
        session: Option<String>,
    },
    /// The user's behaviors (how the tower works): list, show <id>, add, edit <id>,
    /// enable <id>, disable <id>, remove <id>, undo, history.
    Behavior {
        /// list | show | add | edit | enable | disable | remove | undo | history | prompt
        #[arg(default_value = "list")]
        action: String,
        /// The behavior's id (show, edit, enable, disable, remove); for add, its text.
        arg: Vec<String>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        category: Option<String>,
        /// One plain sentence for the user.
        #[arg(long)]
        summary: Option<String>,
        /// edit: the whole rule, rewritten.
        #[arg(long)]
        text: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// What blocked sessions ask, as question sets (JSON). `--session t3`: read that session's dialog now.
    Questions {
        #[arg(long)]
        session: Option<String>,
    },
    /// What only you can decide, in queue order (heaviest first: sessions waiting x how long): what
    /// sessions ask, PRs waiting for a merge, what the tower raised, tasks that failed twice. JSON when
    /// piped. `--space <s>`: that space's own (a muted space's too). `--all`: the last ones that closed too.
    Decisions {
        /// One space's decisions (its name or a part of it).
        #[arg(long)]
        space: Option<String>,
        #[arg(long)]
        json: bool,
        /// Those that closed lately too.
        #[arg(long)]
        all: bool,
    },
    /// Answer a question set: `tower answer <id|session> --json '[{"tab":0,"choice":1}, {"tab":1,"choice":{"other":"…"}}]'`.
    /// Answer a decision (`tower decisions`): `tower answer <id> --choice 0` (an option, by its number) or
    /// `--other "<your words>"`; for one that asks a question, `--json` with its answers works too.
    Answer {
        target: String,
        /// A question set's answers.
        #[arg(long, default_value = "")]
        json: String,
        /// An option, by its number (from 0).
        #[arg(long)]
        choice: Option<usize>,
        /// Your own words.
        #[arg(long)]
        other: Option<String>,
        /// Fill in the answers but don't send them.
        #[arg(long)]
        no_submit: bool,
        /// For a tower or a session: what the user said to it, whole sentences word for word, that this answer goes by.
        #[arg(long, default_value = "")]
        user_said: String,
        /// Drive the dialog from this process, not the voice (for testing).
        #[arg(long, hide = true)]
        here: bool,
    },
    /// The tower's brain: three recommended answers per question, and whether
    /// to answer it itself (`--decision auto`) or ask the user (`escalate`).
    Recommend {
        id: String,
        /// `[{"tab":0,"options":[{"label":"…","why":"…","choice":1}, …]}, …]`; for a
        /// text question also each tab's `"question"`.
        #[arg(long, default_value = "")]
        json: String,
        /// `auto` (routine: the tower answers with recommendation 1) or `escalate` (the user decides).
        #[arg(long)]
        decision: Option<String>,
        /// Why, in a few words.
        #[arg(long, default_value = "")]
        reason: String,
        /// A finished message that asks the user nothing after all.
        #[arg(long)]
        none: bool,
        /// How far the answer reaches: low (stays in the project, can be undone), medium (beyond the
        /// project, shared or remote state, hard to undo) or high. The tower's own floor wins when higher.
        #[arg(long)]
        risk: Option<String>,
        /// Why that risk, in a few words.
        #[arg(long, default_value = "")]
        risk_why: String,
        /// 0 to 1: how sure you are that recommendation 1 is what the user would choose.
        #[arg(long)]
        confidence: Option<f64>,
        /// Why that confidence, in a few words.
        #[arg(long, default_value = "")]
        confidence_why: String,
        /// What it asks, in two to six general words, with no names or numbers ("create a ticket",
        /// "commit and open a PR", "which sprint for the ticket"): the user's answers are kept by it,
        /// and five the same in a row become "always do this?". Use a name the note lists when it asks
        /// the same. Leave it out for a real choice (design, wording, scope).
        #[arg(long, default_value = "")]
        asks: String,
    },
    /// Dismiss a question set, or a decision (it shows no more; nothing is sent).
    /// A tower or a session does it only when the user said so (`--user-said`: their words).
    Dismiss {
        id: String,
        #[arg(long, default_value = "")]
        user_said: String,
    },
    /// Take back an answer that hasn't gone in yet (a question set's or a decision's id): it waits
    /// for its session's turn to end, or in the queue. It never goes in, and its card is open again
    /// with its choices. One that went in already says so, and when. A session takes back the
    /// tower's own answers; the user's only on their word, copied from what they told it since:
    /// `--user-said "<their words>"`. The user has Undo on the card.
    /// With `--why`, a tower takes back a decision it raised itself that is moot (`tower raise`):
    /// it leaves the user's queue, no session is told, and the record says who took it back, when
    /// and why. Never what a session asks, another tower's raise, a PR's merge card, or one the
    /// user put on hold.
    TakeBack {
        id: String,
        #[arg(long, default_value = "")]
        user_said: String,
        /// What makes a raise of the tower's own moot, in a few words: "PR #12 was closed".
        #[arg(long, default_value = "", conflicts_with = "user_said")]
        why: String,
    },
    /// Answer what the user asked back on a decision's card (a `[card]` note has its id): it goes onto
    /// the card, which stays open for their decision, and is said to them. One to three plain
    /// sentences, in their language. `--question`: which of their questions on that card, by the
    /// number in the note; needed as soon as there is more than one.
    Explain {
        id: String,
        #[arg(long)]
        question: Option<u32>,
        text: String,
    },
    /// Put a decision on hold (`tower decisions` has its id): it stays listed, under On hold with
    /// your words, but is not counted, not said and not reminded until it is updated (new commits
    /// or checks on its PRs, its session raises it again), what it waits for looks done (a PR
    /// `--reason` names merges), or `tower unhold`. `--reason`: the user's words, "wait for the
    /// ingest filters, then we go for prod".
    Hold {
        id: String,
        #[arg(long, default_value = "")]
        reason: String,
    },
    /// Let a decision go from hold: it waits for you again, counted, and is said once.
    /// `--why`: what brought it back ("the ingest filters are merged").
    Unhold {
        id: String,
        #[arg(long, default_value = "")]
        why: String,
    },
    /// How session questions are handled: normal (the tower answers routine
    /// ones, the user decides the rest), keep-moving, or ask-everything.
    Policy { policy: Option<String> },
    /// How much the tower tells you: `decisions` (only what you must decide, and answers to what
    /// you ask), `results` (also one receipt when a request is finished) or `everything` (every
    /// delivery, finish and note, as before). `--voice`: what it says out loud: `off` (nothing:
    /// the mute), `decisions` (a decision, once, in a sentence, and nothing else) or `replies`
    /// (the default: its answers too). Neither: what they are. Kept in config.toml.
    Tell {
        /// decisions | results | everything
        level: Option<String>,
        /// off | decisions | replies
        #[arg(long)]
        voice: Option<String>,
    },
    /// Undo what the tower opened for you: `tower undo` (the latest, when it was opened in the
    /// last ten minutes) or `tower undo <id>` (`tower acts` lists them). It ends the sessions that
    /// act opened and removes the worktrees it made for them (each only when nothing in it would
    /// be lost), or closes the space it launched. Refused, saying why, when a session was given
    /// more work since or its worktree holds changes; `--force` undoes it anyway.
    Undo {
        /// The act (`r…`).
        id: Option<String>,
        /// Though work would be lost: the sessions are ended, a worktree with changes is kept.
        #[arg(long)]
        force: bool,
        #[arg(long)]
        json: bool,
    },
    /// What the tower opened for you lately, newest first, with what it assumed and whether it
    /// can be undone (JSON when piped).
    Acts {
        #[arg(long)]
        json: bool,
    },
    /// Put a decision in front of the user (the tower's brain calls it):
    /// `tower raise t5 --why merge "Merge PR #42 into main: the checks pass"`.
    Raise {
        /// The session it is about.
        session: String,
        /// The kind of decision: merge, deploy, delete, data, secrets, money, design, failed, waiting.
        #[arg(long)]
        why: String,
        /// The choices to offer, the recommended one first: `[{"label":"…","why":"…"}]`.
        #[arg(long)]
        options: Option<String>,
        /// What it is about, more than the line says: the command it would run, the plan, the
        /// change (shown with it, cut to about 600 characters).
        #[arg(long)]
        detail: Option<String>,
        /// The decision, in one line.
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// The one line for a finished request (the tower's brain calls it). Shown and said when you
    /// want results (`tower tell results`, or you follow its space); kept in the record otherwise.
    Receipt {
        /// The agenda it closes (`a3`): refused while its tasks are open, and a second time.
        #[arg(long)]
        agenda: Option<String>,
        /// What was done, in one line.
        #[arg(required = true)]
        text: Vec<String>,
    },
    /// What the sessions of a space wrote to each other (`tower queue` from one session to
    /// another), newest last. No space: every space's.
    Thread {
        /// The space (its name or a part of it).
        space: Vec<String>,
        #[arg(long)]
        json: bool,
        /// How many messages.
        #[arg(short, default_value_t = 50)]
        n: usize,
    },
    /// Speak text.
    Say {
        text: Vec<String>,
        /// Cut off what is being said.
        #[arg(long)]
        interrupt: bool,
        /// News, not an answer: it waits its turn behind replies, after a bell.
        #[arg(long)]
        alert: bool,
    },
    /// Stop talking.
    Hush,
    /// Press-to-talk: start or stop a take (default: toggle).
    Talk {
        #[arg(default_value = "toggle")]
        action: String,
    },
    /// Drop the current take without sending it.
    Cancel,
    /// Microphone mode: ptt, handsfree or off.
    Mode { mode: String },
    /// Send text to the brain as if spoken. `--space <space>`: to that space's own brain, when it
    /// has one that can take it (else to the main brain, with the space named).
    /// Run by a session or a tower it goes in as that one's message, as `tower queue` sends it.
    Ask {
        /// The space it is asked in (its name or a part of it).
        #[arg(long)]
        space: Option<String>,
        text: Vec<String>,
    },
    /// Tell the brain when a terminal stops working.
    Watch { terminal: String, note: Vec<String> },
    /// Record a job in the tower's history: `start`, `done`, `failed` or `update`.
    Job {
        /// start | done | failed | update
        action: String,
        /// The session doing it (`t3`, `vps/t2`).
        terminal: String,
        /// start: what it was asked. done/failed: what came of it (one or two sentences).
        text: Vec<String>,
        /// update: where it stands (`working`, `blocked`, ...).
        #[arg(long)]
        status: Option<String>,
    },
    /// Record a summary of what a session has done so far: `tower summary t3 "…"`,
    /// or for a whole space: `tower summary --space b2c "…"` (with `--session t3` to name one).
    Summary {
        /// The session, then the summary (without `--space`); the summary alone with it.
        words: Vec<String>,
        /// Tag it with this Herdr space.
        #[arg(long)]
        space: Option<String>,
        /// The session, with `--space`.
        #[arg(long)]
        session: Option<String>,
    },
    /// Focus one Herdr space: its news is spoken, other spaces' is held for
    /// later (`tower digest`). No space: say which one is focused.
    Focus {
        space: Vec<String>,
        /// Speak every space's news again.
        #[arg(long)]
        clear: bool,
    },
    /// A space is a mission with an end. `tower space goal b2c "Answer support tickets" [--done-when
    /// "the queue is empty"]` ("" clears it; `agenda` is the same; `--by you`: set by hand). A goal
    /// follows the user's requests there: one that adds scope rewrites it, and its history is kept.
    /// `tower space goal-request <space> "<words>" [--dry-run]` weighs words as such a request by hand.
    /// A space with no goal that isn't standing (opened by a chat) gets its first goal from the
    /// user's requests; `tower space goal-backfill <space>|all [--dry-run]` writes it from those so far.
    /// `tower space standing <space>
    /// on|off`: a space you keep (never ready, never closed by the tower, no worktrees).
    /// `tower space report <space> "<text>"`: its closing report. `tower space close <space>
    /// [--force]`: ends its sessions, removes its clean worktrees, archives it (refused while a
    /// session there works or waits for you, unless --force). `tower space resolve <space>
    /// [--force] [--dry-run]`: its goal is achieved; marked so, then closed the same way
    /// (`--dry-run`: what it would end and remove).
    /// `tower space follow|unfollow <space>`: its finished requests' receipts reach you as they land.
    /// `tower space mute|unmute <space>`: what needs you there stays in its own view (`tower decisions
    /// --space <space>`), off the orb's count and out of the main queue.
    /// `tower space review <space> on|off`: whether the PRs its sessions open get a reviewer session
    /// (on by default; off ends one that is open there).
    Space {
        /// goal | agenda | goal-request | goal-backfill | standing | report | close | resolve | follow | unfollow | mute | unmute | review
        what: String,
        space: String,
        text: Vec<String>,
        /// goal: what counts as done.
        #[arg(long)]
        done_when: Option<String>,
        /// goal: who sets it: `you` (the user, by hand: a window, the phone); else the tower's brain.
        #[arg(long)]
        by: Option<String>,
        /// close, resolve: though a session there still works or waits for you.
        #[arg(long)]
        force: bool,
        /// resolve, goal-request, goal-backfill: say what it would do, and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// The PRs' reviews: a PR a session opens in a space with review on gets a reviewer session,
    /// which looks for critical issues only and agrees with the PR's session before you merge.
    /// `tower review [list]`, `show <pr>` (JSON when piped, or `--json`). The reviewer's `report
    /// <pr> --critical <n> "<one line>"` and `agree <pr> ["<one line>"]`; the owner's `fixed <pr>
    /// "<one line>"`. The reviewer of a PR into dev also rules on what only a word or a file's name
    /// flagged (`flag <pr> <kind> real|clear "<why>"`: a cleared one doesn't hold the merge), and on
    /// a check left for dev that can run before the merge (`holds <pr> <check> "<how>"`). A PR is its
    /// key (owner/repo#12), its link, or #12.
    Review {
        /// list | show | report | agree | flag | holds | fixed
        action: Option<String>,
        /// The PR: owner/repo#12, its link, or #12.
        pr: Option<String>,
        /// report: how many critical issues it found (0: none).
        #[arg(long)]
        critical: Option<u32>,
        #[arg(long)]
        json: bool,
        /// The one line.
        text: Vec<String>,
    },
    /// Every Herdr space: focus, goal, state, unread news, sessions (JSON when piped). A space
    /// quiet for a day, or closed, is left out unless `--all`.
    Spaces {
        #[arg(long)]
        all: bool,
    },
    /// Catch up on held news, one space at a time, the most pressing first;
    /// what is printed is marked read.
    Digest {
        /// Only list the spaces with news, in order.
        #[arg(long)]
        list: bool,
        /// Pass over the next space for now (it stays unread).
        #[arg(long)]
        skip: bool,
        /// This space instead of the next.
        #[arg(long)]
        space: Option<String>,
        /// Print it without marking it read.
        #[arg(long)]
        peek: bool,
    },
    /// Record a line of activity in the tower's history.
    Log {
        text: Vec<String>,
        /// The session it is about.
        #[arg(long)]
        session: Option<String>,
    },
    /// The tower's history: jobs and activity (JSON when piped).
    History {
        /// Only jobs: `open` (working or blocked) or `finished`.
        #[arg(long)]
        jobs: Option<String>,
        /// Only this session.
        #[arg(long)]
        session: Option<String>,
        /// How many entries.
        #[arg(short, default_value_t = 30)]
        n: usize,
    },
    /// Bring a terminal (default: the brain) on screen in Herdr.
    Show { terminal: Option<String> },
    /// Install: this binary to ~/.local/bin, config and the brain's folder.
    Install {
        /// No longer needed: the orb has the tower's keys (⌘⇧Space, ⌘⇧Esc, ⌘⇧K).
        #[arg(long, hide = true)]
        keys: bool,
    },
    /// The orb: a small floating window that shows what the tower is doing (`tower up` starts it).
    Orb {
        /// Read state.json from this folder instead of the daemon's (for trying it out).
        #[arg(long, hide = true)]
        ui_dir: Option<PathBuf>,
    },
    /// Check the setup.
    Doctor,
    /// Kokoro speaks a command and Whisper writes it down (no microphone needed).
    Selftest,
    /// Run the voice daemon in the foreground (`tower up` does this in a Herdr terminal).
    Daemon,
    /// Called by the brain's agent when it finishes a turn (a space's own brain names itself).
    #[command(hide = true)]
    Hook {
        kind: String,
        #[arg(allow_hyphen_values = true)]
        args: Vec<String>,
    },
}

fn main() {
    peers::take_pressed();
    if let Err(e) = run(Cli::parse()) {
        eprintln!("tower: {e:#}");
        std::process::exit(1);
    }
}

fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Up { brain: which, no_brain, show, no_orb } => {
            let cfg = config::Config::load()?;
            config::Config::write_default_if_missing()?;
            if !no_orb {
                match orb::spawn() {
                    Ok(true) => println!("Orb started (⌘⇧K shows or hides it)."),
                    Ok(false) => {}
                    Err(e) => eprintln!("tower: the orb didn't start: {e:#}"),
                }
            }
            println!("Starting the voice (Whisper and Kokoro load in a few seconds; the first run downloads Kokoro) ...");
            brain::launch_voice()?;
            println!("Voice ready. Microphone mode: {}.", cfg.mode);
            if !no_brain {
                let which = which.unwrap_or_else(|| cfg.brain.clone());
                let address = brain::launch(&cfg, &which)?;
                println!("Brain ({which}) running as {address}.");
                if cfg.brains.per_space {
                    println!("Each open space gets a tower of its own (tower-<space>) with its first session: tower status lists them.");
                }
                if show {
                    show_terminal(&address)?;
                }
                let _ = protocol::send(&Request::Say { text: "Tower online.".into(), interrupt: true, kind: String::new(), from: None, brain: None });
            }
            Ok(())
        }
        Cmd::Down { keep_brain } => {
            let _ = protocol::send(&Request::Quit);
            brain::stop(brain::VOICE_NAME);
            if !keep_brain {
                // The spaces' own first: nothing is left to start them again.
                let own = brains::stop_space_brains();
                brain::stop(brain::NAME);
                if !own.is_empty() {
                    println!("Stopped the spaces' own brains: {}.", own.join(", "));
                }
            }
            println!("Tower stopped.");
            Ok(())
        }
        Cmd::Model { model, effort, restart, json } => brains::cmd_model(model, effort, restart, json),
        Cmd::Queue { args } => queue_cmd(&args),
        Cmd::Dispatch { json, dry_run, force } => dispatch::run(&json, dry_run, force),
        Cmd::Progress { session, question, by, json } => progress_cmd(session.as_deref(), &question.join(" "), &by, json),
        Cmd::Sessions { terminal } => {
            let v = protocol::send(&Request::Sessions)?.state.unwrap_or_default();
            let all = v["sessions"].as_array().cloned().unwrap_or_default();
            // A name means its terminal's address.
            let want = terminal.as_deref().map(|t| hc::get(t).and_then(|v| v["address"].as_str().map(String::from)).unwrap_or_else(|| t.to_string()));
            let mine: Vec<Value> = all.into_iter().filter(|s| want.as_deref().is_none_or(|t| s["terminal"] == t)).collect();
            if std::io::stdout().is_terminal() {
                for s in &mine {
                    let said = s["said"].as_str().unwrap_or("");
                    let said: String = said.chars().take(100).collect();
                    println!(
                        "{:<6} {:<12} {:<8} {}  prompt: {}  said: {}",
                        s["terminal"].as_str().unwrap_or(""),
                        s["app"].as_str().unwrap_or(""),
                        s["state"].as_str().unwrap_or(""),
                        s["cwd"].as_str().unwrap_or(""),
                        s["prompt"].as_str().unwrap_or("").chars().take(60).collect::<String>(),
                        said
                    );
                }
            } else {
                print_json(&json!(mine));
            }
            Ok(())
        }
        Cmd::Hooks { action } => install::agent_hooks(&action),
        Cmd::Mute { action } => {
            let r = protocol::send(&Request::Mute { action })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let muted = r.state.as_ref().and_then(|s| s["muted"].as_bool()).unwrap_or(false);
            println!("{}", if muted { "Muted: the tower says nothing (tower mute off to hear it again)." } else { "Not muted: the tower talks." });
            Ok(())
        }
        Cmd::Automerge { action } => automerge_cmd(&action),
        Cmd::Drive { action, space, text, json } => drive_cmd(&action, space.as_deref().unwrap_or(""), &text, json),
        // Merges into dev wait with dev deploys: only the user's word ends that.
        Cmd::Deploys { action, .. } if action.trim() == "go" && let Err(e) = users_word(peers::caller()) => bail!("the user said to wait with dev deploys, and only they end that. {e}"),
        Cmd::Deploys { action, words, space } => deploys_cmd(&action, &words.join(" "), space.as_deref(), &deploys::path(), history::now_ms()).map(|l| println!("{l}")),
        Cmd::Youtrack { action, args } => youtrack_cmd(&action, &args),
        Cmd::ClaudeCode { action, since, to, changelog, json } => claude_code::cmd(&action, since.as_deref(), to.as_deref(), changelog.as_deref(), json),
        Cmd::TodoTools { action } => todo_tools_cmd(&action),
        Cmd::Advisor { model } => advisor_cmd(&model),
        Cmd::SessionModel { model, effort, json } => session_model_cmd(model.as_deref(), effort.as_deref(), json),
        Cmd::Scoring { action, value, low, medium, json } => scoring_cmd(&action, value.as_deref(), low, medium, json),
        Cmd::Releases { space, json } => releases_cmd(space.as_deref(), json),
        Cmd::Finding { action, id, from, title, what, repo, places, repro, evidence, url, off_goal, not_same, new, dry_run, bug_sessions, sessions, memory, free_percent, swap_gb, json } => {
            let action = action.unwrap_or_else(|| "queue".into());
            findings::cmd(findings::Args { action, id, from, title, what, repo, places, repro, evidence, url, off_goal, not_same, new, dry_run, bug_sessions, sessions, memory, free_percent, swap_gb, json })
        }
        Cmd::Impact { pr, verdict, text, json } => impact_cmd(&pr, verdict.as_deref(), &text.join(" "), json),
        Cmd::Pr { action, pr, why, session, space, json } if action == "track" => track_cmd(&pr, session.as_deref(), space.as_deref(), json && why.is_empty()),
        Cmd::Pr { action, pr, why, .. } => pr_cmd(&action, &pr, &why.join(" ")),
        Cmd::Validate { pr, check, status, evidence, predicted: Some(predicted), json } if check.is_none() && status.is_none() && evidence.is_none() => predicted_cmd(&pr, &predicted, json),
        Cmd::Validate { predicted: Some(_), .. } => bail!("tower validate <pr> --predicted <plan>:<n> takes no check: re-link it first, then report"),
        Cmd::Validate { pr, check, status, evidence, json, .. } => validate_cmd(&pr, check.as_deref(), status.as_deref(), evidence.as_deref(), json),
        Cmd::MacVoice { action } => {
            let on = if protocol::is_running() {
                let r = protocol::send(&Request::MacVoice { action })?;
                if !r.ok {
                    bail!("{}", r.error.unwrap_or_default());
                }
                r.state.as_ref().and_then(|s| s["voice_on_mac"].as_bool()).unwrap_or(false)
            } else {
                // The voice isn't running: kept for when it starts.
                let now = config::Config::load()?.voice_on_mac;
                let on = match action.as_str() {
                    "on" => true,
                    "off" => false,
                    "toggle" => !now,
                    "status" | "" => now,
                    _ => bail!("tower mac-voice on|off|toggle|status"),
                };
                if on != now {
                    phone::set_voice_on_mac(on)?;
                }
                on
            };
            println!(
                "{}",
                if on { "Voice on this Mac: everything the tower says plays here, never on a phone." } else { "Voice as routed: a phone that is the voice plays it (this Mac otherwise)." }
            );
            Ok(())
        }
        Cmd::Restart { brain: brains_too } => {
            let _ = protocol::send(&Request::Quit);
            brain::stop(brain::VOICE_NAME);
            brain::launch_voice()?;
            println!("Voice restarted.");
            if brains_too {
                // By the voice, which outlives them (this command may run in a brain's own terminal).
                let r = protocol::send(&Request::Brains { action: "restart".into(), space: String::new() })?;
                if !r.ok {
                    bail!("{}", r.error.unwrap_or_default());
                }
                let names: Vec<String> = r.state.unwrap_or_default()["restarted"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect();
                match names.is_empty() {
                    true => println!("No brain was running: nothing to restart (tower up starts the main one)."),
                    false => println!("Restarting the brains: {}.", names.join(", ")),
                }
            }
            Ok(())
        }
        Cmd::Status => {
            let r = protocol::send(&Request::Status)?;
            print_json(&r.state.unwrap_or_default());
            Ok(())
        }
        Cmd::Agents { all } => agents(all),
        Cmd::Start { account, name, cwd, on, space, new_space, no_watch, agenda, title, plan_id, plan_stage, no_track, no_worktree, no_act, force, needs_mcp, model, effort, task } => {
            // A model or effort that is none: refused before a space or a worktree is made for it.
            let runs = config::RunsOn::of(config::session_model(), model.as_deref(), effort.as_deref())?;
            // Before a space or a worktree is made for it. (On another machine: not this disk's.)
            if on.is_none() {
                disk::hold_start(force)?;
            }
            let tag = (!no_track).then(|| agenda::Tag { agenda, title: title.unwrap_or_default(), plan_id: plan_id.unwrap_or_default(), stage: plan_stage.unwrap_or_default(), ..Default::default() });
            let space = space.map(|s| spaces::Asked { name: s, new: new_space });
            start(account.as_deref(), &name, cwd, on.as_deref(), space.as_ref(), no_watch, tag, &task.join(" "), no_worktree, !no_act, force, &needs_mcp, &runs)
        }
        Cmd::Launch { goal, setup, name, force, dry_run, draft, adjust, prior, repo, title, done_when, account, plan, review, no_review, story_file, needs_mcp, model, effort, json } => {
            let goal = goal.join(" ");
            if draft {
                ticket::cmd(&goal, setup.as_deref(), adjust.as_deref(), prior.as_deref(), json)
            } else {
                let review = match (review, no_review) {
                    (true, _) => Some(true),
                    (_, true) => Some(false),
                    _ => None,
                };
                let home_space = if name.is_none() { home::launch_home(&home::caller()) } else { None };
                let ask = launch::Ask {
                    setup: setup.as_deref(),
                    name: name.as_deref(),
                    repos: &repo,
                    title: title.as_deref(),
                    done_when: done_when.as_deref(),
                    account: account.as_deref(),
                    plan: plan.as_deref(),
                    review,
                    story: story_file.as_deref(),
                    needs_mcp: &needs_mcp,
                    model: model.as_deref(),
                    effort: effort.as_deref(),
                    // Run by a space's own tower with no --name: into its space, never a new one by accident.
                    home: home_space.as_deref(),
                    force,
                };
                launch::cmd(&goal, &ask, dry_run, json)
            }
        }
        Cmd::Plan { args } => plans::cmd(&args),
        Cmd::Setups { json } => setups::cmd_list(json),
        Cmd::Setup { action, name, account, about, repo, was } => match action.as_str() {
            "add" => setups::cmd_add(&name.join(" "), account.as_deref(), about.as_deref(), &repo, was.as_deref()),
            "remove" | "rm" | "delete" => setups::cmd_remove(&name.join(" ")),
            other => bail!("tower setup {other}: use `tower setup add \"<name>\" --account <account> --repo <folder>` or `tower setup remove \"<name>\"` (`tower setups` lists them)"),
        },
        Cmd::Missions { json } => missions::cmd_missions(json),
        Cmd::Brief { what, history, json } => briefs::cmd_brief(&what.join(" "), history, json),
        Cmd::Agenda { action, args, all, force, title, space } => agenda_cmd(&action, &args, all, force, title, space),
        Cmd::Introduce { space, dry_run } => introduce_cmd(&space.join(" "), dry_run),
        Cmd::Reopen { action, spaces, dry_run, json } => reopen_cmd(action.as_deref().unwrap_or("list"), &spaces, dry_run, json),
        Cmd::Open { url, session, account } => {
            let account = match account {
                Some(a) => accounts::resolve(Some(&a), &accounts::list()?)?,
                None => links::account_now(&url, session.as_deref()),
            };
            let went = accounts::open_link(&url, account.as_deref())?;
            println!("Opened in {went}{}.", account.map(|a| format!(" (the {a} account's)")).unwrap_or_default());
            Ok(())
        }
        Cmd::Accounts { words, .. } if words.first().is_some_and(|w| w == "browser") => accounts_browser(&words[1..]),
        Cmd::Accounts { words, refresh, json, .. } if words.first().is_some_and(|w| w == "mcp" || w == "mcps") => accounts_mcp(words.get(1).map(String::as_str), refresh, json),
        Cmd::Accounts { words, .. } if !words.is_empty() => {
            bail!("tower accounts: no {:?} (only `tower accounts browser [<account> [<browser>]]` and `tower accounts mcp [<account>]`)", words[0])
        }
        Cmd::Accounts { usage: true, json, .. } => accounts_usage(json),
        Cmd::Accounts { on, refresh, json, .. } => list_accounts(on.as_deref(), refresh, json),
        Cmd::JobRunning { action, what, pid, until, minutes, session } => {
            job_running(&action, what.as_deref().unwrap_or(""), pid, until.as_deref().unwrap_or(""), minutes, session.as_deref())
        }
        Cmd::Failover { action, target, to, json } => failover_cmd(action.as_deref().unwrap_or("status"), target.as_deref().unwrap_or(""), to.as_deref().unwrap_or(""), json),
        Cmd::Project { name } => {
            let asked = name.join(" ");
            match projects::best(&asked) {
                Some((m, others)) => {
                    print_json(&json!({ "folder": m.folder, "others": others.iter().map(|o| &o.folder).collect::<Vec<_>>() }));
                    Ok(())
                }
                None => bail!("no project folder fits {asked:?} under {}", projects::roots().iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(", ")),
            }
        }
        Cmd::Behavior { action, arg, title, category, summary, text, json } => behavior_cmd(&action, &arg, title, category, summary, text, json),
        Cmd::Questions { session } => {
            let v = match session {
                Some(t) => match daemon::asks::detect(&t) {
                    Some(set) => serde_json::to_value(set)?,
                    None => bail!("{t} isn't blocked on a dialog the tower can read"),
                },
                None => protocol::send(&Request::Questions)?.state.unwrap_or_default(),
            };
            print_json(&v);
            Ok(())
        }
        Cmd::Decisions { space, json, all } => decisions_cmd(space, json, all),
        Cmd::Answer { target, json, choice, other, no_submit, user_said, here } => {
            let decision = decisions::is_id(&target);
            let answers: Value = match (choice, other, json.trim()) {
                // A decision takes its option's number or the user's words; a question set, the same for its one question.
                (Some(n), _, _) if decision => json!({ "choice": n }),
                (None, Some(text), _) if decision => json!({ "other": text }),
                (Some(n), _, _) => json!([{ "tab": 0, "choice": n }]),
                (None, Some(text), _) => json!([{ "tab": 0, "choice": { "other": text } }]),
                (None, None, "") => bail!(
                    "tower answer <id> --json '[{{\"tab\":0,\"choice\":1}}]' (a question set), or --choice <n> / --other \"<words>\" (a decision: tower decisions)"
                ),
                (None, None, j) => serde_json::from_str(j).map_err(|e| anyhow::anyhow!("--json: {e}"))?,
            };
            if here {
                // It types past the daemon, which knows on whose word: the user's own shell only.
                if peers::who(peers::caller().as_deref()) != peers::Caller::User {
                    bail!("--here is for a shell of the user's own in Herdr");
                }
                let Some(set) = daemon::asks::detect(&target) else { bail!("{target} isn't blocked on a dialog the tower can read") };
                let answers: Vec<questions::Answer> = serde_json::from_value(answers)?;
                let mut term = questions::Hc { address: set.session.clone() };
                return match questions::drive(&mut term, &set, &answers, !no_submit) {
                    Ok(()) => {
                        println!("Answered {} ({}).", set.id, set.kind);
                        Ok(())
                    }
                    Err(stop) => bail!("stopped at {stop}"),
                };
            }
            // Who answered a decision: the terminal this runs in (a session, a tower), else a shell.
            let mut answers = answers;
            if decision && let Some(o) = answers.as_object_mut() {
                o.insert("by".into(), serde_json::json!(crate::peers::caller().map(|t| format!("terminal:{t}")).unwrap_or_else(|| "cli".into())));
            }
            let v = answers::answer_as(&target, answers, !no_submit, peers::caller(), &user_said)?;
            if !decision {
                println!("Answered{}.", if no_submit { " (filled in, not sent)" } else { "" });
            } else if std::io::stdout().is_terminal() {
                let n = |k: &str| v[k].as_array().map(Vec::len).unwrap_or(0);
                match v["state"].as_str() {
                    Some("answering") => println!("Answering {target}: its answer is going in to {} session(s).", n("answered")),
                    _ if !v["task"].is_null() => println!("Answered {target}: its task {} is {}.", v["task"].as_str().unwrap_or(""), if v["abandoned"].is_null() { "sent again" } else { "dropped" }),
                    _ => println!("Answered {target}: \"{}\" went to {} session(s).", v["answer"].as_str().unwrap_or(""), n("sent")),
                }
            } else {
                print_json(&v);
            }
            Ok(())
        }
        Cmd::Recommend { id, json, decision, reason, none, risk, risk_why, confidence, confidence_why, asks } => {
            if let Some(r) = &risk
                && scoring::Risk::parse(r).is_none()
            {
                bail!("--risk is low, medium or high");
            }
            if confidence.is_some_and(|c| !(0.0..=1.0).contains(&c)) {
                bail!("--confidence is between 0 and 1");
            }
            let recs: Value = if none || json.trim().is_empty() { Value::Null } else { serde_json::from_str(&json).map_err(|e| anyhow::anyhow!("--json: {e}"))? };
            if !none && recs.is_null() {
                bail!("give --json with the recommendations, or --none");
            }
            if let Some(d) = &decision
                && d != "auto"
                && d != "escalate"
            {
                bail!("--decision is auto or escalate");
            }
            let r = protocol::send(&Request::Recommend { id: id.clone(), recs, decision, reason, none, risk, risk_why, confidence, confidence_why, asks })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let v = r.state.unwrap_or_default();
            match (none, v["decision"].as_str()) {
                (true, _) => println!("{id}: closed, it asks nothing."),
                (_, Some("auto")) => println!("{id}: answering it for the user ({}; {}).", v["reason"].as_str().unwrap_or(""), v["scores"]["line"].as_str().unwrap_or("")),
                (_, d) => println!("{id}: for the user to decide ({}; {}).", if d.is_some() { v["reason"].as_str().unwrap_or("") } else { "" }, v["scores"]["line"].as_str().unwrap_or("")),
            }
            Ok(())
        }
        Cmd::TakeBack { id, user_said, why } => take_back_cmd(&id, &user_said, &why),
        Cmd::Explain { id, question, text } => {
            let r = protocol::send(&Request::Explain { id: id.trim().into(), question, text, from: peers::caller() })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let v = r.state.unwrap_or_default();
            println!("On the card, under question {} (\"{}\"), and said to the user: {} stays open for their decision.", v["question"], v["words"].as_str().unwrap_or_default(), id.trim());
            Ok(())
        }
        Cmd::Dismiss { id, user_said } => {
            answers::dismiss_as(&id, peers::caller(), &user_said)?;
            println!("Dismissed {id}.");
            Ok(())
        }
        Cmd::Hold { id, reason } => hold_cmd(&id, &reason, false),
        Cmd::Unhold { id, why } => hold_cmd(&id, &why, true),
        Cmd::Policy { policy } => {
            let Some(p) = policy else {
                let now = protocol::send(&Request::Status).ok().and_then(|r| r.state).and_then(|s| s["question_policy"].as_str().map(String::from));
                println!("{}", now.unwrap_or_else(|| config::Config::load().map(|c| c.question_policy).unwrap_or_else(|_| "normal".into())));
                return Ok(());
            };
            answers::set_policy(&p)?;
            println!("Questions: {p}.");
            Ok(())
        }
        Cmd::Screenshot { images, session, caption } => screenshots::cmd(&images, session, caption),
        Cmd::Screenshots { last, session } => screenshots::cmd_list(last, session.as_deref()),
        Cmd::Phone { action, id, value, json } => phone::cmd(&action, id.as_deref(), value.as_deref(), json),
        Cmd::Say { text, interrupt, alert } => {
            ok(Request::Say { text: text.join(" "), interrupt, kind: if alert { "alert".into() } else { String::new() }, from: peers::caller(), brain: None })
        }
        Cmd::Tell { level, voice } => tell_cmd(level.as_deref(), voice.as_deref()),
        Cmd::Undo { id, force, json } => undo_cmd(id.as_deref(), force, json),
        Cmd::Acts { json } => acts_cmd(json),
        Cmd::Raise { session, why, options, detail, text } => {
            let options: Option<Value> = match options.as_deref().map(str::trim).filter(|o| !o.is_empty()) {
                Some(o) => match serde_json::from_str::<Value>(o) {
                    Ok(v) if v.is_array() => Some(v),
                    Ok(_) => bail!("--options is a list: '[{{\"label\":\"…\",\"why\":\"…\"}}]'"),
                    Err(e) => bail!("--options: {e}"),
                },
                None => None,
            };
            let detail = detail.map(|d| d.trim().to_string()).unwrap_or_default();
            let r = protocol::send(&Request::Raise { session, why, text: text.join(" "), options, detail, from: peers::caller() })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let v = r.state.unwrap_or_default();
            if std::io::stdout().is_terminal() {
                let (id, name, session) = (v["id"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or(""), v["session"].as_str().unwrap_or(""));
                if let Some(next) = v["next"].as_str() {
                    // A merge raise: not shown on its own (it waits for its PR's merge card, or went into it).
                    println!("{id}: {next}");
                } else if v["new"] == true {
                    println!("Raised for the user as {id}, about {name} ({session}). It is shown, and said once: don't say or raise it again.");
                } else {
                    println!(
                        "Already in front of the user as {id} ({}; raised {} time(s), {} session(s) waiting): nothing new is shown or said.",
                        v["title"].as_str().unwrap_or(""),
                        v["count"],
                        v["waiting"]
                    );
                }
            } else {
                print_json(&v);
            }
            Ok(())
        }
        Cmd::Receipt { agenda, text } => {
            let r = protocol::send(&Request::Receipt { text: text.join(" "), agenda, from: peers::caller() })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let v = r.state.unwrap_or_default();
            if std::io::stdout().is_terminal() {
                println!("{}", if v["told"] == true { "Receipt shown and said to the user." } else { "Receipt kept in the record: nothing is shown or said (`tower tell results`, or `tower space follow <space>`, to hear them)." });
            } else {
                print_json(&v);
            }
            Ok(())
        }
        Cmd::Thread { space, json, n } => peers::cmd(&space.join(" "), json, n),
        Cmd::Hush => ok(Request::Hush),
        Cmd::Talk { action } => ok(Request::Talk { action }),
        Cmd::Cancel => ok(Request::Cancel),
        Cmd::Mode { mode } => ok(Request::Mode { mode }),
        Cmd::Ask { space, text } => ok(Request::Ask { text: text.join(" "), space: space.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()), from: peers::caller() }),
        Cmd::Job { action, terminal, text, status } => {
            let text = text.join(" ");
            match action.as_str() {
                "start" => println!("{}", history::job_start(&terminal, &text)),
                "done" => {
                    history::job_update(&terminal, history::JobState::Done, &text);
                    agenda_judged(&terminal, true, &text);
                }
                "failed" => {
                    history::job_update(&terminal, history::JobState::Failed, &text);
                    agenda_judged(&terminal, false, &text);
                }
                "update" => match history::JobState::parse(status.as_deref().unwrap_or("working")) {
                    history::JobState::Other(s) => bail!("tower job update --status {s}: use working, blocked, done, failed, error or exited"),
                    st => history::job_update(&terminal, st, &text),
                },
                other => bail!("tower job {other}: use start, done, failed or update"),
            }
            Ok(())
        }
        Cmd::Summary { words, space, session } => {
            match space {
                Some(sp) => {
                    let names = spaces::known(&spaces::live(), &history::load(), &spaces::load());
                    let sp = spaces::resolve(&sp, &names).unwrap_or(sp);
                    history::record_space("summary", &sp, session.as_deref(), &words.join(" "));
                }
                None => {
                    let Some((terminal, text)) = words.split_first() else {
                        bail!("tower summary <terminal> \"<text>\" (or --space <space>)")
                    };
                    history::record_session("summary", terminal, &text.join(" "), None);
                }
            }
            Ok(())
        }
        Cmd::Focus { space, clear } => spaces::cmd_focus(Some(space.join(" ")).filter(|s| !s.is_empty()), clear),
        Cmd::Space { what, space, text, done_when, by, force, dry_run } => match what.as_str() {
            // No goal given (`tower space goal <space>`): read, not cleared; `""` clears it.
            "goal" | "agenda" => missions::cmd_goal(space, missions::goal_words(&text), done_when, by),
            "goal-request" => goals::cmd_request(&space, &text.join(" "), dry_run),
            // The space's name may be several words; `all`: every open space with no goal.
            "goal-backfill" => goals::cmd_backfill(&std::iter::once(space).chain(text).collect::<Vec<_>>().join(" "), dry_run),
            "report" => missions::cmd_report(space, text.join(" ")),
            // The space's name may be several words.
            "standing" => missions::cmd_standing(std::iter::once(space).chain(text).collect()),
            "close" => missions::cmd_close(std::iter::once(space).chain(text).collect::<Vec<_>>().join(" "), force),
            "resolve" => missions::cmd_resolve(std::iter::once(space).chain(text).collect::<Vec<_>>().join(" "), force, dry_run),
            "follow" | "unfollow" => spaces::cmd_follow(std::iter::once(space).chain(text).collect::<Vec<_>>().join(" "), what == "follow"),
            "mute" | "unmute" => spaces::cmd_mute(std::iter::once(space).chain(text).collect::<Vec<_>>().join(" "), what == "mute"),
            "review" => missions::cmd_review(std::iter::once(space).chain(text).collect()),
            other => bail!(
                "tower space {other}: use `tower space goal <space> \"<goal>\" [--done-when \"<…>\"] [--by you]`, `goal-request <space> \"<the user's words>\" [--dry-run]`, `goal-backfill <space>|all [--dry-run]`, `standing <space> on|off`, `review <space> on|off`, `report <space> \"<text>\"`, `close <space> [--force]`, `resolve <space> [--force] [--dry-run]`, or `follow|unfollow|mute|unmute <space>`"
            ),
        },
        Cmd::Review { action, pr, critical, json, text } => review_cmd(action.as_deref().unwrap_or("list"), pr.as_deref().unwrap_or(""), critical, &text.join(" "), json),
        Cmd::Spaces { all } => spaces::cmd_spaces(all),
        Cmd::Digest { list, skip, space, peek } => spaces::cmd_digest(list, skip, space, peek),
        Cmd::Log { text, session } => {
            match session {
                Some(s) => history::record_session("note", &s, &text.join(" "), None),
                None => history::record("note", &text.join(" ")),
            }
            Ok(())
        }
        Cmd::History { jobs, session, n } => show_history(jobs.as_deref(), session.as_deref(), n),
        Cmd::Watch { terminal, note } => {
            ok(Request::Watch { terminal: terminal.clone(), note: note.join(" "), account: None })?;
            println!("Watching {terminal}: you'll get a [watch] message when it stops working. End your turn now.");
            Ok(())
        }
        Cmd::Show { terminal } => show_in_front(terminal.as_deref().unwrap_or(brain::NAME)),
        Cmd::Install { keys } => install::install(keys),
        Cmd::Orb { ui_dir } => orb::run(ui_dir),
        Cmd::Doctor => install::doctor(),
        Cmd::Daemon => daemon::run(),
        Cmd::Selftest => selftest::run(),
        Cmd::Hook { kind, args } => {
            let arg = args.first().map(String::as_str);
            match kind.as_str() {
                // A space's own brain's hooks say whose they are: `tower hook claude tower-<space>`.
                "claude" => hooks::claude_stop(arg),
                "claude-notify" => hooks::claude_notify(arg),
                // Its turn ended on an error: the request it began with gets no answer.
                "claude-failed" => hooks::claude_failed(arg),
                "codex" => hooks::codex(&args),
                "activity-prompt" => activity::hook("prompt"),
                "activity-pre" => activity::hook("pre"),
                "activity-post" => activity::hook("post"),
                // Every agent session's hooks: `tower hook agent claude|codex`.
                "agent" => hooks::agent(arg.unwrap_or("claude")),
                // The brain's Bash calls: one hand-off per task.
                "brain-guard" => hooks::brain_guard(),
                _ => {}
            }
            Ok(())
        }
    }
}

/// `tower review …`: what the daemon keeps of the PRs' reviews (`list` and
/// `show` read `reviews.json` when it isn't running), and the reviewer's
/// and the owner's word on one.
fn review_cmd(action: &str, pr: &str, critical: Option<u32>, text: &str, as_json: bool) -> Result<()> {
    let action = action.trim().to_lowercase();
    if !["list", "show", "report", "agree", "fixed", "flag", "holds"].contains(&action.as_str()) {
        bail!("tower review {action}: use list, show <pr>, report <pr> --critical <n> \"<one line>\", agree <pr> [\"<one line>\"], flag <pr> <kind> real|clear \"<why>\", holds <pr> <check> \"<how it can run now>\" or fixed <pr> \"<one line>\"");
    }
    if action != "list" && pr.trim().is_empty() {
        bail!("tower review {action} <pr>: the PR's key (owner/repo#12), its link, or #12");
    }
    if action == "report" && critical.is_none() {
        bail!("tower review report <pr> --critical <n> \"<one line>\" (0 when nothing is critical)");
    }
    if action == "fixed" && text.trim().is_empty() {
        bail!("tower review fixed <pr> \"<one line: what you fixed>\"");
    }
    let v = if protocol::is_running() {
        let r = protocol::send(&Request::Review { action: action.clone(), pr: pr.trim().to_string(), critical, text: text.to_string(), from: peers::caller() })?;
        if !r.ok {
            bail!("{}", r.error.unwrap_or_default());
        }
        r.state.unwrap_or_default()
    } else {
        let book = reviews::Book::load_from(&reviews::path());
        match action.as_str() {
            "list" => json!({ "reviews": book.reviews.iter().rev().map(reviews::Review::view).collect::<Vec<_>>() }),
            "show" => json!({ "review": book.find(pr, None)?.view() }),
            _ => bail!("the tower's voice isn't running (tower up): a review's word goes to it"),
        }
    };
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let read = |r: &Value| serde_json::from_value::<reviews::Review>(r.clone()).unwrap_or_default();
    match action.as_str() {
        "flag" | "holds" => {
            let left: Vec<&str> = v["to_rule"].as_array().into_iter().flatten().filter_map(|k| k.as_str()).collect();
            println!("{}: noted.{}", v["pr"].as_str().unwrap_or(pr), if left.is_empty() { String::new() } else { format!(" Still to rule on: {}", left.join(", ")) });
        }
        "list" => {
            let list = v["reviews"].as_array().cloned().unwrap_or_default();
            if list.is_empty() {
                println!("No reviews yet: a PR a session opens in a space with review on gets one.");
            }
            for r in &list {
                println!("{}", reviews::row(&read(r)));
            }
        }
        "show" => {
            let r = read(&v["review"]);
            println!("{}", reviews::row(&r));
            println!("  {} · owner {} ({}) · reviewer {} ({}) · in {}", r.url, r.owner_name, r.owner, r.reviewer_name, r.reviewer, r.folder);
            for s in &r.steps {
                let n = s.critical.map(|n| format!(" {n} critical")).unwrap_or_default();
                let by = if s.by.is_empty() { String::new() } else { format!(" by {}", s.by) };
                println!("  {} {}{n}{by}{}", phone::ago(s.at_ms), s.what, if s.text.is_empty() { String::new() } else { format!(": {}", s.text) });
            }
            for f in v["to_rule"].as_array().into_iter().flatten() {
                println!("  to rule on: {}: {}", f["what"].as_str().unwrap_or(""), f["how"].as_str().unwrap_or(""));
            }
            for c in v["on_dev"].as_array().into_iter().flatten() {
                println!("  on dev after the merge: {} {}", c["check"].as_str().unwrap_or(""), c["what"].as_str().unwrap_or(""));
            }
        }
        "report" => {
            let r = read(&v["review"]);
            match (r.status, v["noted_owner"] == true, v["decision"].as_str()) {
                (reviews::Status::Stuck, _, Some(id)) => println!("{}: round {} and no agreement. It is the user's now ({id}); their word comes to you both.", r.short(), r.rounds),
                (_, true, _) => println!("{}: round {}, {} critical. The tower told its owner who you are and what to do; the comments themselves are yours to send (tower queue {}).", r.short(), r.rounds, r.critical, r.owner),
                _ if r.critical == 0 => println!("{}: nothing critical. Approve it and agree: tower review agree {}.", r.short(), r.key),
                _ => println!("{}: round {}, {} critical, kept.", r.short(), r.rounds, r.critical),
            }
        }
        "agree" => println!("{}: agreed. The review is over; its reviewer session ends now.", read(&v["review"]).short()),
        _ => {
            let r = read(&v["review"]);
            println!("{}: kept. Tell the reviewer yourself (tower queue {} \"…\"): it checks again.", r.short(), r.reviewer);
        }
    }
    Ok(())
}

fn show_history(jobs: Option<&str>, session: Option<&str>, n: usize) -> Result<()> {
    let entries = history::load();
    let mine = |s: &str| session.is_none_or(|want| s == want);
    if let Some(which) = jobs {
        let open = match which {
            "open" => true,
            "finished" | "done" => false,
            other => bail!("--jobs {other}: use open or finished"),
        };
        let list: Vec<_> = history::jobs(&entries).into_iter().filter(|j| j.open() == open && mine(&j.session)).take(n).collect();
        if std::io::stdout().is_terminal() {
            for j in &list {
                println!(
                    "{:<9} {:<10} {:<16} {:<10} {}{}",
                    j.status,
                    j.session,
                    j.name,
                    j.account.as_deref().unwrap_or("-"),
                    j.title,
                    if j.summary.is_empty() { String::new() } else { format!(" — {}", j.summary) }
                );
            }
        } else {
            let rows: Vec<Value> = list.iter().map(|j| j.row()).collect();
            print_json(&json!(rows));
        }
        return Ok(());
    }
    let list: Vec<_> = entries.iter().rev().filter(|e| mine(e.session.as_deref().unwrap_or(""))).take(n).collect();
    if std::io::stdout().is_terminal() {
        for e in list.iter().rev() {
            let account = e.account.as_deref().map(|a| format!("[{a}] ")).unwrap_or_default();
            println!("{:<8} {:<10} {account}{}", e.kind, e.session.as_deref().unwrap_or(""), e.text);
        }
    } else {
        print_json(&serde_json::to_value(&list)?);
    }
    Ok(())
}

/// `tower tell [decisions|results|everything] [--voice off|decisions|replies]`:
/// how much it tells and what it says out loud, or set them.
/// `tower releases [<space>]`: the release tracks as the daemon last worked them out.
fn releases_cmd(space: Option<&str>, as_json: bool) -> Result<()> {
    let state: serde_json::Value = std::fs::read_to_string(config::ui_dir().join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let all = state["releases"].as_object().cloned().unwrap_or_default();
    let want = space.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
    let picked: Vec<(&String, &serde_json::Value)> = all.iter().filter(|(k, _)| want.as_deref().is_none_or(|w| k.to_lowercase().contains(w))).collect();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&serde_json::json!(picked.iter().map(|(k, v)| ((*k).clone(), (*v).clone())).collect::<serde_json::Map<_, _>>()));
        return Ok(());
    }
    if picked.is_empty() {
        println!("{}", if want.is_some() { "No release track for that space: it has no PR the tower tracks." } else { "No space has PRs the tower tracks." });
    }
    for (name, t) in picked {
        let summary = t["summary"].as_str().unwrap_or("");
        println!("{name}{}", if summary.is_empty() { String::new() } else { format!(": {summary}") });
        for r in t["repos"].as_array().into_iter().flatten() {
            println!("  {}", r["repo"].as_str().unwrap_or(""));
            for l in r["lines"].as_array().into_iter().flatten().filter_map(|l| l.as_str()) {
                println!("    {l}");
            }
            for c in r["changes"].as_array().into_iter().flatten() {
                println!("    #{} {}: {}", c["number"], c["title"].as_str().unwrap_or(""), c["stage_line"].as_str().unwrap_or(""));
            }
        }
    }
    Ok(())
}

/// `tower pr track <pr> [--session <address>] [--space <space>]`.
fn track_cmd(pr: &str, session: Option<&str>, space: Option<&str>, as_json: bool) -> Result<()> {
    let clean = |s: Option<&str>| s.map(str::trim).filter(|s| !s.is_empty()).map(String::from);
    let r = protocol::send(&Request::TrackPr { pr: pr.trim().to_string(), session: clean(session), space: clean(space), from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    println!("{}: {}", v["pr"].as_str().unwrap_or(pr), v["line"].as_str().unwrap_or("tracked"));
    Ok(())
}

/// `tower pr cant-fix <pr> "<why>"`, `tower pr resolve <pr>`.
fn pr_cmd(action: &str, pr: &str, why: &str) -> Result<()> {
    if action == "resolve" {
        let r = protocol::send(&Request::ResolvePr { pr: pr.trim().to_string(), by: "cli".into() })?;
        if !r.ok {
            bail!("{}", r.error.unwrap_or_default());
        }
        let v = r.state.unwrap_or_default();
        println!(
            "{}: {}",
            v["pr"]["key"].as_str().unwrap_or(pr),
            v["line"].as_str().unwrap_or(if v["asked"] == true { "its session was asked to resolve it" } else { "being resolved already" })
        );
        return Ok(());
    }
    if matches!(action, "hold" | "go") {
        let r = protocol::send(&Request::HoldPr { pr: pr.trim().to_string(), words: why.trim().to_string(), go: action == "go", from: peers::caller() })?;
        if !r.ok {
            bail!("{}", r.error.unwrap_or_default());
        }
        let v = r.state.unwrap_or_default();
        println!("{}: {}", v["pr"].as_str().unwrap_or(pr), v["line"].as_str().unwrap_or(""));
        return Ok(());
    }
    if action != "cant-fix" {
        bail!("tower pr cant-fix <pr> \"<why you can't resolve its conflicts>\", tower pr resolve <pr>, or tower pr track <pr> --session <address>");
    }
    if why.trim().is_empty() {
        bail!("say why: tower pr cant-fix {pr} \"<why you can't resolve its conflicts>\"");
    }
    let r = protocol::send(&Request::CantFix { pr: pr.trim().to_string(), why: why.trim().to_string(), from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    println!("{}: {}", v["pr"].as_str().unwrap_or(pr), v["line"].as_str().unwrap_or("it goes to the user"));
    Ok(())
}

/// `tower impact <pr> [breaks|clean "<words>"]`.
fn impact_cmd(pr: &str, verdict: Option<&str>, text: &str, as_json: bool) -> Result<()> {
    let verdict = verdict.unwrap_or("").trim();
    if !verdict.is_empty() && text.trim().is_empty() {
        bail!("tower impact <pr> {verdict} \"<what breaks and who uses it (repo, file, function), or what you compiled or ran>\"");
    }
    let r = protocol::send(&Request::Impact { pr: pr.trim().to_string(), verdict: verdict.to_string(), text: text.trim().to_string(), from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    println!("{}: {}", v["pr"].as_str().unwrap_or(""), v["line"].as_str().unwrap_or("who depends on it wasn't checked"));
    if let Some(why) = v["uncleared"].as_str() {
        println!("A clean check doesn't clear it: {why}.");
    }
    for d in v["impact"]["dependents"].as_array().into_iter().flatten() {
        let within = d["within"].as_str().filter(|w| !w.is_empty()).map(|w| format!(" in {w}")).unwrap_or_default();
        println!("  {} uses {}: {} {}:{}{within}", d["repo"].as_str().unwrap_or(""), d["uses"].as_str().unwrap_or(""), d["repo"].as_str().unwrap_or(""), d["file"].as_str().unwrap_or(""), d["line"]);
    }
    Ok(())
}

/// `tower validate <pr> --predicted <plan>:<n>`: the PR is that predicted
/// PR of its plan (`tower plan remap`, but only onto one no other PR has).
fn predicted_cmd(pr: &str, predicted: &str, as_json: bool) -> Result<()> {
    let (id, n) = plans::predicted_of(predicted)?;
    let r = protocol::send(&Request::Plan {
        action: "remap".into(),
        id: id.clone(),
        form: String::new(),
        ticket: String::new(),
        draft: None,
        text: String::new(),
        url: String::new(),
        who: String::new(),
        launched: None,
        prs: None,
        body: Some(serde_json::json!({ "n": n, "pr": pr.trim(), "free_only": true, "from": peers::caller() })),
    })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let had = v["had"].as_str().filter(|h| *h != format!("{id}#{n}")).map(|h| format!(" (it was {})", h.replace('#', "'s PR "))).unwrap_or_default();
    println!("{} is plan {id}'s PR {n} now{had}: {}", v["pr"].as_str().unwrap_or(""), v["title"].as_str().unwrap_or(""));
    for c in v["validation"]["checks"].as_array().into_iter().flatten() {
        println!("  {} {}: {}", c["id"].as_str().unwrap_or(""), c["status"].as_str().unwrap_or(""), c["what"].as_str().unwrap_or(""));
    }
    Ok(())
}

/// `tower validate <pr> [<check> <status> --evidence "…"]`.
fn validate_cmd(pr: &str, check: Option<&str>, status: Option<&str>, evidence: Option<&str>, as_json: bool) -> Result<()> {
    let (check, status) = (check.unwrap_or("").trim(), status.unwrap_or("").trim());
    if !check.is_empty() && status.is_empty() {
        bail!("tower validate <pr> {check} passed|failed|not-run|after-merge --evidence \"<what shows it>\"");
    }
    if !check.is_empty() && evidence.is_none_or(|e| e.trim().is_empty()) {
        bail!("give its evidence: --evidence \"<the test output, a screenshot's path, a log, why it wasn't run, or why only dev can show it>\"");
    }
    let r = protocol::send(&Request::Validate {
        pr: pr.trim().to_string(),
        check: check.to_string(),
        status: status.to_string(),
        evidence: evidence.unwrap_or("").to_string(),
        from: peers::caller(),
    })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let of = v["planned"].as_str().and_then(|p| p.split_once('#')).map(|(id, n)| format!(" (plan {id}'s PR {n})")).unwrap_or_default();
    println!("{}{of}: {}", v["pr"].as_str().unwrap_or(""), v["line"].as_str().unwrap_or("no planned checks"));
    for c in v["validation"]["checks"].as_array().into_iter().flatten() {
        println!("  {} {}: {}", c["id"].as_str().unwrap_or(""), c["status"].as_str().unwrap_or(""), c["what"].as_str().unwrap_or(""));
    }
    if let Some(h) = v["hint"].as_str() {
        println!("{h}");
    }
    Ok(())
}

/// `tower deploys [status] | wait [--space S] ["words"] | go [--space S]`: the
/// user's word to wait with dev deploys (`deploys::Holds`). What it says.
fn deploys_cmd(action: &str, words: &str, space: Option<&str>, path: &std::path::Path, now: u64) -> Result<String> {
    let mut holds = deploys::Holds::load(path);
    let space = space.map(str::trim).filter(|s| !s.is_empty());
    let place = space.map(|s| format!("in {s}")).unwrap_or_else(|| "everywhere".into());
    match action.trim() {
        "wait" | "hold" => {
            let hold = deploys::Hold::new(space, words, &[], now);
            let until = if hold.until_ms.is_some() { "for a day" } else { "until you say go (tower deploys go)" };
            holds.wait(hold, now);
            holds.save(path)?;
            Ok(format!("Dev deploys {place} are yours to decide {until}."))
        }
        "go" => {
            let ended = holds.go(space, &[], now);
            if ended > 0 {
                holds.save(path)?;
            }
            let left = match holds.over(space, &[], now) {
                None => "",
                Some(h) if h.unread => " The file with your word on dev deploys can't be read, so they wait everywhere: tower deploys go, without a space, ends it.",
                Some(_) => " You said to wait everywhere, and that still stands: tower deploys go, without a space, ends it.",
            };
            Ok(match ended {
                0 => format!("Nothing was on hold {place}.{left}"),
                _ => format!("The tower starts dev deploys itself again {place}.{left}"),
            })
        }
        "status" | "" => {
            if !std::io::stdout().is_terminal() {
                return Ok(holds.view(now).to_string());
            }
            let view = holds.view(now);
            let on_hold = view["on_hold"].as_array().cloned().unwrap_or_default();
            let mut out = "The tower starts dev deploys and adds the deploy label itself. Production, and a deploy that carries a database migration, are yours.".to_string();
            for h in on_hold {
                let at = h["space"].as_str().filter(|s| !s.is_empty()).map(|s| format!("in {s}")).unwrap_or_else(|| "everywhere".into());
                if h["unread"] == true {
                    out.push_str("\nOn hold everywhere: the file with your word on dev deploys can't be read. They go on once it reads again, or with tower deploys go.");
                    continue;
                }
                out.push_str(&format!("\nOn hold {at}: \"{}\"{}", h["words"].as_str().unwrap_or(""), if h["until_ms"].is_null() { ", until you say go" } else { ", for a day" }));
            }
            Ok(out)
        }
        _ => bail!("tower deploys [status] | wait [--space <space>] [\"<your words>\"] | go [--space <space>]"),
    }
}

/// `tower automerge on|off|status`: `[prs] auto_merge` in config.toml,
/// which the daemon reads as it goes (no restart). `on` takes the user's word; `off`, and asking, anyone's.
fn automerge_cmd(action: &str) -> Result<()> {
    let path = config::config_file();
    let said = config::state_dir().join("auto-merge-wider-said");
    let reach = config::Config::from_text(&config::read_text(&path)?)?.prs.reach(daemon::automerge::nobody_to_ask(&said));
    let (now, changed) = match action.trim() {
        "on" => {
            users_word(peers::giver()).map_err(|e| anyhow::anyhow!("auto-merge is switched on by the user. {e}"))?;
            let changed = config::set_auto_merge(&path, true)? || reach.asked();
            (prscore::Reach::On, changed)
        }
        "off" => (prscore::Reach::Off, config::set_auto_merge(&path, false)?),
        "status" | "" => (reach, false),
        _ => bail!("tower automerge on|off|status"),
    };
    if !std::io::stdout().is_terminal() {
        println!("{}", serde_json::json!({ "auto_merge": now.merges(), "asked": now.asked(), "changed": changed }));
    } else if now.asked() {
        let until = if now.merges() { "until then it merges low-risk PRs only, as before" } else { "until then every merge is yours" };
        println!("Auto-merge waits for you to say whether the tower may merge every reviewed PR into dev: {until}. Answer its card (tower decisions), or tower automerge on|off.");
    } else if now.merges() {
        println!("Auto-merge is on: the tower merges a PR into dev itself once its reviewer agrees and its CI passes. Yours: a database migration, secrets, money, deleting data, a real infrastructure or deploy change, a real auth or security change, a confirmed break for someone else's code, a PR you hold, one with a check that failed or could have run and didn't, and every merge into main or prod.");
    } else {
        println!("Auto-merge is off: every PR is yours to merge.");
    }
    Ok(())
}

/// `tower drive …` (`crate::drive`): the switch is `[drive] enabled` in
/// config.toml, read by the daemon as it goes; the rest it answers itself.
fn drive_cmd(action: &str, space: &str, text: &[String], json: bool) -> Result<()> {
    let action = action.trim();
    let json = json || !std::io::stdout().is_terminal();
    if matches!(action, "on" | "off") {
        // "on <space>" would read as switching that space alone.
        if !space.trim().is_empty() {
            bail!("tower drive {action} is for every space; for one: tower drive stop|go \"{}\"", space.trim());
        }
        let on = action == "on";
        let path = config::config_file();
        let was = config::read_text(&path)?;
        let now = config::Config::from_text(&was)?.drive.enabled;
        // On is the user's word, as go is; off only adds a wait.
        if on {
            users_word(peers::giver()).map_err(|e| anyhow::anyhow!("driving is switched on by the user. {e}"))?;
        }
        if on != now {
            let new = config::with_table_key(&was, "drive", "enabled", if on { "true" } else { "false" });
            // Kept only once it reads back as asked.
            if config::Config::from_text(&new)?.drive.enabled != on {
                bail!("couldn't set [drive] enabled in {}", path.display());
            }
            config::write_text(&path, &new)?;
            missions::poke();
        }
        // What waits to go in is taken back now, not at the tower's next look.
        if !on && protocol::is_running() {
            let _ = protocol::send(&Request::Drive { action: "off".into(), space: String::new(), item: None, text: String::new(), from: peers::giver() });
        }
        if json {
            println!("{}", serde_json::json!({ "drive": on, "changed": on != now }));
        } else if on {
            println!("Driving is on: when a space with a goal stops short of it, its tower hands out the next step, until every done-when is shown. For one space: tower drive stop <space> \"<your words>\".");
        } else {
            println!("Driving is off: a space that stops waits for you.");
        }
        return Ok(());
    }
    let (item, words) = match (action, text.split_first()) {
        ("met", Some((n, rest))) => (Some(n.trim_end_matches('.').parse::<usize>().map_err(|_| anyhow::anyhow!("\"{n}\" is no number: tower drive met <space> <number> \"<evidence>\""))?), rest.join(" ")),
        _ => (None, text.join(" ")),
    };
    let r = protocol::send(&Request::Drive { action: action.into(), space: space.trim().into(), item, text: words, from: peers::giver() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if json {
        println!("{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }
    if action != "status" {
        println!("{}", v["next"].as_str().unwrap_or("Done."));
        return Ok(());
    }
    println!("Driving is {}.", if v["enabled"] == true { "on" } else { "off" });
    for s in v["spaces"].as_array().into_iter().flatten() {
        println!("\n{} · {}\n  {}", s["space"].as_str().unwrap_or(""), s["state"].as_str().unwrap_or(""), s["line"].as_str().unwrap_or(""));
        if let Some(next) = s["next"].as_str() {
            println!("  latest step, to {}: {}", s["next_to"].as_str().unwrap_or("?"), briefs::clip(next, 200));
        }
        for (n, i) in s["items"].as_array().into_iter().flatten().enumerate() {
            println!("  {} {}. {}{}", if i["met"] == true { "✓" } else { "·" }, n + 1, i["text"].as_str().unwrap_or(""), i["evidence"].as_str().map(|e| format!(" ({})", briefs::clip(e, 120))).unwrap_or_default());
        }
    }
    Ok(())
}

/// `tower youtrack …`: `[youtrack]` in config.toml (read by the daemon as it
/// goes), its token in the Keychain, and the daemon's tickets.
fn youtrack_cmd(action: &str, args: &[String]) -> Result<()> {
    use anyhow::Context as _;
    let path = config::config_file();
    let text = config::read_text(&path)?;
    let now = config::Config::from_text(&text)?.youtrack;
    let write = |key: &str, value: String| -> Result<config::YoutrackCfg> {
        let new = config::with_table_key(&text, "youtrack", key, &value);
        let read = config::Config::from_text(&new).with_context(|| format!("setting [youtrack] {key}"))?.youtrack;
        config::write_text(&path, &new)?;
        Ok(read)
    };
    let quoted = |v: &str| toml::Value::String(v.trim().to_string()).to_string();
    let status = |c: &config::YoutrackCfg| {
        let token = youtrack::token().is_some();
        println!("YouTrack tickets: {}", if c.enabled { "on" } else { "off" });
        println!("  url:      {}", if c.url.trim().is_empty() { "(not set)" } else { c.url.trim() });
        println!("  project:  {}", if c.project.trim().is_empty() { "(not set)" } else { c.project.trim() });
        for (repo, p) in &c.repo_projects {
            println!("    {repo} → {p}");
        }
        println!("  type:     {}", if c.issue_type.trim().is_empty() { "(the project's default)" } else { c.issue_type.trim() });
        println!("  for PRs in: {}", c.github_owners.join(", "));
        println!("  link on the PR: {}", if c.link_pr { "yes (a comment with the ticket's link)" } else { "no" });
        println!("  token:    {}", if token { "in the Keychain" } else { "none (tower youtrack token)" });
        let made = prs::load_from(&config::ui_dir()).into_values().filter(|p| p.ticket.is_some()).count();
        println!("  PRs with a ticket: {made}");
        if let Some(m) = youtrack::missing(c, token) {
            println!("Missing: {m}");
        }
    };
    match (action.trim(), args.iter().map(String::as_str).collect::<Vec<_>>().as_slice()) {
        ("status" | "", _) => status(&now),
        ("on", _) => {
            if let Some(m) = youtrack::missing(&now, youtrack::token().is_some()) {
                bail!("not yet: set {m} first");
            }
            status(&write("enabled", "true".into())?);
        }
        ("off", _) => {
            write("enabled", "false".into())?;
            println!("YouTrack tickets are off: none are made (the ones made are kept).");
        }
        ("set", [key, value @ ..]) if !value.is_empty() => {
            let v = value.join(" ");
            let c = match *key {
                "url" => {
                    if !v.trim().starts_with("https://") && !v.trim().starts_with("http://") {
                        bail!("the URL starts with https://");
                    }
                    write("url", quoted(&v))?
                }
                "project" => write("project", quoted(&v))?,
                "project-for" | "repo-project" => {
                    let Some((repo, project)) = v.trim().split_once(' ') else { bail!("tower youtrack set project-for <repo> <PROJECT> (or <repo> none)") };
                    let table = config::with_table_key(&text, "youtrack.repo_projects", &quoted(repo), &quoted(project));
                    let table = if project.trim() == "none" { text.lines().filter(|l| l.split('=').next().map(str::trim) != Some(quoted(repo).as_str())).collect::<Vec<_>>().join("\n") + "\n" } else { table };
                    let read = config::Config::from_text(&table)?.youtrack;
                    config::write_text(&path, &table)?;
                    read
                }
                "type" | "issue_type" => write("issue_type", quoted(&v))?,
                "owners" | "github_owners" => {
                    let list: Vec<toml::Value> = v.split([',', ' ']).filter(|o| !o.trim().is_empty()).map(|o| toml::Value::String(o.trim().into())).collect();
                    write("github_owners", toml::Value::Array(list).to_string())?
                }
                "link-pr" | "link_pr" => write("link_pr", (matches!(v.trim(), "on" | "yes" | "true")).to_string())?,
                _ => bail!("tower youtrack set url|project|type|owners|link-pr <value>"),
            };
            status(&c);
        }
        ("token", ["clear"]) => {
            println!("{}", if youtrack::forget_token()? { "The YouTrack token is out of the Keychain." } else { "There was no YouTrack token in the Keychain." });
        }
        ("token", []) => {
            let t = if std::io::stdin().is_terminal() {
                eprint!("YouTrack permanent token (not shown): ");
                read_hidden()?
            } else {
                let mut s = String::new();
                std::io::stdin().read_line(&mut s)?;
                s
            };
            youtrack::store_token(t.trim())?;
            println!("Kept in the Keychain ({} / {}). Check it with `tower youtrack check`.", youtrack::KEYCHAIN_SERVICE, youtrack::KEYCHAIN_ACCOUNT);
        }
        ("check", _) => {
            let token = youtrack::token().context("no token: tower youtrack token")?;
            if let Some(m) = youtrack::missing(&now, true) {
                bail!("set {m} first");
            }
            let real = youtrack::Real::new(&now, token);
            println!("YouTrack {}: the token is {}", youtrack::base(&now), real.me()?);
            use youtrack::Remote as _;
            let id = real.project_id(&now.project)?;
            println!("Project {}: there ({id})", now.project.trim());
            for (repo, p) in &now.repo_projects {
                match real.project_id(p) {
                    Ok(pid) => println!("  {repo} → {p}: there ({pid})"),
                    Err(e) => bail!("{repo} → {p}: {e:#}"),
                }
            }
            let types = real.types(&id);
            match now.issue_type.trim() {
                "" if !types.is_empty() => println!("Type: the project's default (it has {})", types.join(", ")),
                "" => println!("Type: the project's default"),
                t if types.is_empty() => println!("Type {t}: the project's types couldn't be read; YouTrack says when a ticket is made"),
                t if types.iter().any(|x| x.eq_ignore_ascii_case(t)) => println!("Type {t}: there"),
                t => bail!("the project has no type {t} (it has {})", types.join(", ")),
            }
        }
        ("now", _) => {
            let r = protocol::send(&Request::Youtrack { action: "now".into(), id: String::new(), no_link: false })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let did = r.state.unwrap_or_default()["did"].as_array().cloned().unwrap_or_default();
            if did.is_empty() {
                println!("Nothing due: every open PR in {} has its ticket.", now.github_owners.join(", "));
            }
            for d in did {
                println!("{}: {}", d["pr"].as_str().unwrap_or(""), d["did"].as_str().unwrap_or(""));
            }
        }
        ("try", [what, rest @ ..]) => {
            let no_link = rest.contains(&"--no-link");
            let r = protocol::send(&Request::Youtrack { action: "try".into(), id: what.to_string(), no_link })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            for d in r.state.unwrap_or_default()["did"].as_array().cloned().unwrap_or_default() {
                println!("{}: {}", d["pr"].as_str().unwrap_or(""), d["did"].as_str().unwrap_or(""));
            }
        }
        ("backfill", [file, rest @ ..]) => {
            let (apply, verify) = (rest.contains(&"--apply"), rest.contains(&"--verify"));
            let plan_path = std::path::PathBuf::from(file);
            let text = std::fs::read_to_string(&plan_path).with_context(|| format!("reading {}", plan_path.display()))?;
            let plan: backfill::Plan = serde_json::from_str(&text).with_context(|| format!("reading the plan {}", plan_path.display()))?;
            // Tickets stay as they are set (`[youtrack] enabled`): this only makes the plan's.
            let token = youtrack::token().context("no YouTrack token (`tower youtrack token`)")?;
            if let Some(m) = youtrack::missing(&now, true) {
                bail!("YouTrack isn't set up: {m}");
            }
            let real = youtrack::Real::new(&now, token);
            let done_path = backfill::done_path(&plan_path);
            let mut done: backfill::Done = std::fs::read_to_string(&done_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
            if verify {
                let (lines, bad) = backfill::verify(&plan, &done, &now, &real)?;
                for l in &lines {
                    println!("{l}");
                }
                if bad > 0 {
                    bail!("{bad} of {} not as planned", lines.len());
                }
                println!("All {} as planned: each PR has exactly one ticket.", lines.len());
            } else {
                let known = prs::load_from(&config::ui_dir());
                let mut save = |d: &backfill::Done| {
                    // A dry run writes nothing, not even what it found.
                    if !apply {
                        return;
                    }
                    if let Err(e) = serde_json::to_vec_pretty(d).map_err(anyhow::Error::from).and_then(|b| crate::save::whole(&done_path, b).map_err(Into::into)) {
                        eprintln!("couldn't keep {}: {e:#}", done_path.display());
                    }
                };
                let res = backfill::run(&plan, &mut done, &now, &real, &known, apply, &mut save);
                save(&done);
                for l in res? {
                    println!("{l}");
                }
                if !apply {
                    println!("(Nothing was written: --apply makes it.)");
                }
            }
        }
        ("remove", [id]) => {
            if home::caller() != home::Caller::Other {
                bail!("only from a shell: a session or a tower doesn't take back tickets");
            }
            let r = protocol::send(&Request::Youtrack { action: "remove".into(), id: id.to_string(), no_link: false })?;
            if !r.ok {
                bail!("{}", r.error.unwrap_or_default());
            }
            let v = r.state.unwrap_or_default();
            println!("Deleted {} (of {}); {}.", v["deleted"].as_str().unwrap_or(""), v["pr"].as_str().unwrap_or(""), v["comment"].as_str().unwrap_or(""));
        }
        _ => bail!("tower youtrack [status|on|off|set <key> <value>|token [clear]|check|now|remove <ID>|backfill <plan.json> [--apply|--verify]]"),
    }
    Ok(())
}

/// A line typed at the terminal, not echoed.
fn read_hidden() -> Result<String> {
    use std::os::fd::AsRawFd as _;
    let fd = std::io::stdin().as_raw_fd();
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    let got = unsafe { libc::tcgetattr(fd, &mut t) } == 0;
    if got {
        let mut quiet = t;
        quiet.c_lflag &= !libc::ECHO;
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &quiet) };
    }
    let mut s = String::new();
    let r = std::io::stdin().read_line(&mut s);
    if got {
        unsafe { libc::tcsetattr(fd, libc::TCSANOW, &t) };
    }
    eprintln!();
    r?;
    Ok(s)
}

/// `tower scoring [show|preset|set|learn|answered]`: `[scoring]` in config.toml.
fn scoring_cmd(action: &str, value: Option<&str>, low: Option<f64>, medium: Option<f64>, json_out: bool) -> Result<()> {
    let path = config::config_file();
    let text = config::read_text(&path)?;
    let now = config::Config::from_text(&text)?.scoring;
    let write = |set: &[(&str, String)]| -> Result<scoring::Thresholds> {
        let mut new = text.clone();
        for (k, v) in set {
            new = config::with_table_key(&new, "scoring", k, v);
        }
        let read = config::Config::from_text(&new)?.scoring;
        config::write_text(&path, &new)?;
        Ok(read)
    };
    let plain = json_out || !std::io::stdout().is_terminal();
    let said = |t: &scoring::Thresholds| {
        format!(
            "Low risk is answered for you from confidence {:.2}, medium from {:.2}, high never{}; learning from your answers is {}.",
            t.low,
            t.medium,
            t.preset_name().map(|p| format!(" ({p})")).unwrap_or_default(),
            if t.learn { "on" } else { "off" }
        )
    };
    let changed = match action {
        "preset" => {
            let name = value.unwrap_or("").trim();
            let Some(p) = scoring::Thresholds::preset(name) else { bail!("tower scoring preset fewer|balanced|careful") };
            Some(write(&[("low", format!("{}", p.low)), ("medium", format!("{}", p.medium))])?)
        }
        "set" => {
            if low.is_none() && medium.is_none() {
                bail!("tower scoring set --low <0..1> --medium <0..1>");
            }
            if [low, medium].iter().flatten().any(|v| !(0.0..=1.0).contains(v)) {
                bail!("a threshold is between 0 and 1");
            }
            let mut set = vec![];
            if let Some(l) = low {
                set.push(("low", format!("{l}")));
            }
            if let Some(m) = medium {
                set.push(("medium", format!("{m}")));
            }
            Some(write(&set)?)
        }
        "learn" => {
            let on = match value.unwrap_or("").trim() {
                "on" => true,
                "off" => false,
                _ => bail!("tower scoring learn on|off"),
            };
            Some(write(&[("learn", on.to_string())])?)
        }
        "answered" => {
            let entries = history::load_tail(4 << 20);
            let rows: Vec<Value> = entries
                .iter()
                .rev()
                .filter(|e| e.kind == "answered" && e.status.as_deref() == Some("auto"))
                .take(30)
                .map(|e| json!({ "at": e.at, "session": e.session, "name": e.name, "space": e.space, "text": e.text }))
                .collect();
            if plain {
                print_json(&json!({ "answered": rows }));
            } else if rows.is_empty() {
                println!("Nothing was answered for you lately.");
            } else {
                for r in &rows {
                    let at = r["at"].as_u64().map(|ms| chrono_hm(ms)).unwrap_or_default();
                    println!("{at}  {} ({}): {}", r["name"].as_str().unwrap_or(""), r["session"].as_str().unwrap_or(""), r["text"].as_str().unwrap_or(""));
                }
            }
            return Ok(());
        }
        "show" | "" => None,
        other => bail!("tower scoring {other}: show, preset, set, learn or answered"),
    };
    let t = changed.clone().unwrap_or(now);
    let learned: scoring::Learned = std::fs::read_to_string(config::state_dir().join("learning.json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    let standing = standing::Standing::load(&standing::path(), &learned);
    if plain {
        print_json(&json!({ "scoring": t, "preset": t.preset_name(), "changed": changed.is_some(), "learned": learned, "always": standing.kinds }));
        return Ok(());
    }
    println!("{}", said(&t));
    if changed.is_none() {
        if learned.kinds.is_empty() {
            println!("No answers of yours learned from yet.");
        } else {
            println!("What your answers taught it (agreed with its pick / overrode it):");
            for (k, v) in &learned.kinds {
                println!("  {:<60} {} / {}", k, v.agreed, v.overridden);
            }
        }
        let rules: Vec<(&String, &standing::Row)> = standing.kinds.iter().filter(|(_, r)| !r.behavior.is_empty()).collect();
        if !rules.is_empty() {
            println!("What you said to always do (tower behavior remove <id> ends one):");
            for (k, r) in rules {
                println!("  {:<60} {} ({})", standing::said_as(k, r), r.meaning, if standing::live(&r.behavior) { r.behavior.as_str() } else { "its behavior is off or removed: you're asked again" });
            }
        }
        println!("What it answered for you lately: tower scoring answered");
    }
    Ok(())
}

/// "14:05" in local time.
fn chrono_hm(ms: u64) -> String {
    let secs = (ms / 1000) as libc::time_t;
    // SAFETY: localtime_r fills the struct we own.
    let tm = unsafe {
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&secs, &mut tm);
        tm
    };
    format!("{:02}-{:02} {:02}:{:02}", tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min)
}

/// `tower todo-tools on|off|status`: `[sessions] todo_tools` in config.toml.
fn todo_tools_cmd(action: &str) -> Result<()> {
    let path = config::config_file();
    let text = config::read_text(&path)?;
    let now = config::Config::from_text(&text)?.sessions.todo_tools;
    let on = match action.trim() {
        "on" => true,
        "off" => false,
        "status" | "" => now,
        _ => bail!("tower todo-tools on|off|status"),
    };
    if on != now {
        let new = config::with_table_key(&text, "sessions", "todo_tools", if on { "true" } else { "false" });
        // Kept only once it reads back as asked.
        if config::Config::from_text(&new)?.sessions.todo_tools != on {
            bail!("couldn't set [sessions] todo_tools in {}", path.display());
        }
        config::write_text(&path, &new)?;
    }
    if !std::io::stdout().is_terminal() {
        println!("{}", serde_json::json!({ "todo_tools": on, "changed": on != now }));
    } else if on {
        println!("Task lists are on: the sessions the tower starts keep one, and their progress shows as step N of M.");
    } else {
        println!("Task lists are off: the sessions the tower starts get Claude Code's default, and their progress shows the call at work.");
    }
    Ok(())
}

/// A config.toml's text with `[sessions] model` and `effort` set (those given;
/// "default": the account's own), read back before it is kept.
fn with_session_model(text: &str, model: Option<&str>, effort: Option<&str>) -> Result<String> {
    let asked = |v: Option<&str>, parse: fn(&str) -> Result<String>| v.map(|v| if config::is_accounts_own(v) { Ok("default".to_string()) } else { parse(v) }).transpose();
    let (model, effort) = (asked(model, brains::parse_model)?, asked(effort, brains::parse_effort)?);
    let mut out = text.to_string();
    for (key, v) in [("model", &model), ("effort", &effort)] {
        if let Some(v) = v {
            out = config::with_table_key(&out, "sessions", key, &format!("{v:?}"));
        }
    }
    let now = config::Config::from_text(&out)?.sessions;
    if model.is_some_and(|m| m != now.model) || effort.is_some_and(|e| e != now.effort) {
        bail!("couldn't set [sessions] model and effort in {}", config::config_file().display());
    }
    Ok(out)
}

/// `tower session-model [<model>] [--effort <level>]`.
fn session_model_cmd(model: Option<&str>, effort: Option<&str>, as_json: bool) -> Result<()> {
    let path = config::config_file();
    let text = config::read_text(&path)?;
    let was = config::Config::from_text(&text)?.sessions.runs_on();
    let new = with_session_model(&text, model, effort)?;
    if new != text {
        config::write_text(&path, &new)?;
    }
    let now = config::Config::from_text(&new)?.sessions.runs_on();
    let changed = now != was;
    let runs = config::RunsOn::of(now, None, None)?;
    if as_json || !std::io::stdout().is_terminal() {
        println!("{}", serde_json::json!({ "model": runs.model, "effort": runs.effort, "changed": changed }));
    } else {
        println!("The sessions the tower opens start on {}, from the next one on. One that runs keeps its own.", runs.says());
    }
    Ok(())
}

/// `tower advisor <model>|off|status`: `[sessions] advisor` in config.toml.
fn advisor_cmd(model: &str) -> Result<()> {
    let path = config::config_file();
    let text = config::read_text(&path)?;
    let was = config::Config::from_text(&text)?.sessions.advisor;
    let want = match model.trim() {
        "status" | "" => was.clone(),
        m if m.eq_ignore_ascii_case("off") || m.eq_ignore_ascii_case("none") => "off".to_string(),
        m if m.chars().all(|c| c.is_ascii_alphanumeric() || "-_.[]".contains(c)) => m.to_string(),
        m => bail!("{m:?} isn't a model name: tower advisor <model>|off|status"),
    };
    let changed = config::advisor_of(&want) != config::advisor_of(&was);
    if changed {
        let new = config::with_table_key(&text, "sessions", "advisor", &format!("{want:?}"));
        // Kept only once it reads back as asked.
        if config::Config::from_text(&new)?.sessions.advisor != want {
            bail!("couldn't set [sessions] advisor in {}", path.display());
        }
        config::write_text(&path, &new)?;
    }
    let now = config::advisor_of(&want);
    let over = now.is_some() && config::advisor_is_over();
    if !std::io::stdout().is_terminal() {
        let mut v = serde_json::json!({ "advisor": now, "changed": changed });
        if over {
            v["note"] = "Claude Code's advisor turned off on 5 January 2027: sessions start without it".into();
        }
        println!("{v}");
    } else {
        match now {
            Some(m) if over => println!("Set to {m}, but Claude Code's advisor turned off on 5 January 2027: the sessions the tower opens start without it."),
            Some(m) => println!("The sessions the tower opens get {m} as their advisor (claude --advisor {m}), from the next one on."),
            None => println!("The sessions the tower opens get no advisor, from the next one on."),
        }
    }
    Ok(())
}

fn tell_cmd(level: Option<&str>, voice: Option<&str>) -> Result<()> {
    let level = level.map(tell::parse).transpose()?;
    let voice = voice.map(tell::parse_voice).transpose()?;
    let (level, voice) = if protocol::is_running() {
        // The voice keeps them, shows them, and has the brain read its instructions again.
        let r = protocol::send(&Request::Tell { level: level.map(|l| l.word().into()), voice: voice.map(|v| v.word().into()) })?;
        if !r.ok {
            bail!("{}", r.error.unwrap_or_default());
        }
        let v = r.state.unwrap_or_default();
        (
            v["level"].as_str().and_then(tell::Level::parse).unwrap_or_else(tell::level),
            v["voice"].as_str().and_then(tell::Voice::parse).unwrap_or_else(tell::voice),
        )
    } else {
        // The voice isn't running: kept for when it starts.
        if let Some(l) = level {
            tell::set(l)?;
        }
        if let Some(v) = voice {
            tell::set_voice(v)?;
        }
        (level.unwrap_or_else(tell::level), voice.unwrap_or_else(tell::voice))
    };
    if std::io::stdout().is_terminal() {
        println!("{level}. {}", level.says());
        println!("Voice: {voice}. {}", voice.says());
    } else {
        print_json(&json!({ "level": level.word(), "voice": voice.word() }));
    }
    Ok(())
}

/// `tower undo [<id>] [--force]`: the daemon ends what that act opened.
fn undo_cmd(id: Option<&str>, force: bool, as_json: bool) -> Result<()> {
    let r = protocol::send(&Request::Act { action: "undo".into(), id: id.map(String::from), force, act: None, from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
    } else {
        println!("{} ({}: {})", v["closing"].as_str().unwrap_or("Undone."), v["act"]["id"].as_str().unwrap_or(""), v["act"]["line"].as_str().unwrap_or(""));
    }
    Ok(())
}

/// `tower acts`: what the tower opened lately.
fn acts_cmd(as_json: bool) -> Result<()> {
    let r = protocol::send(&Request::Act { action: "list".into(), id: None, force: false, act: None, from: None })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let list = v["acts"].as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("Nothing was opened lately.");
    }
    for a in list {
        let how = match (a["state"].as_str(), a["undo"]["possible"].as_bool()) {
            (Some("undone"), _) => "undone".to_string(),
            (_, Some(true)) => "can be undone".to_string(),
            _ => format!("undo needs --force: {}", a["undo"]["why"].as_str().unwrap_or("")),
        };
        let assumed: Vec<String> = a["assumed"].as_array().into_iter().flatten().map(|c| format!("{} {} ({})", c["what"].as_str().unwrap_or(""), c["value"].as_str().unwrap_or(""), c["why"].as_str().unwrap_or(""))).collect();
        println!("{}  {}  [{how}]", a["id"].as_str().unwrap_or(""), a["line"].as_str().unwrap_or(""));
        if !assumed.is_empty() {
            println!("    assumed: {}", assumed.join("; "));
        }
    }
    Ok(())
}

fn ok(req: Request) -> Result<()> {
    let r = protocol::send(&req)?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    Ok(())
}

/// Whether a command of `from`'s carries the user's word (`peers::Caller`): asked of
/// the daemon, which knows what a tower is working on.
fn users_word(from: Option<String>) -> Result<(), String> {
    match protocol::is_running() {
        true => protocol::send(&Request::UsersWord { from }).map_err(|e| format!("{e:#}")).and_then(|r| if r.ok { Ok(()) } else { Err(r.error.unwrap_or_default()) }),
        false if peers::by_button(from.as_deref()) => Ok(()),
        false => peers::who(from.as_deref()).users_word(),
    }
}

/// An id as `tower queue list` prints it (`#3` or `3`).
fn queue_id(s: &str) -> Result<u64> {
    s.trim_start_matches('#').parse().map_err(|_| anyhow::anyhow!("{s} isn't an id (tower queue list shows them)"))
}

/// `tower take-back <id>`: an answer, or (`why`) a raise of the tower's own.
fn take_back_cmd(id: &str, said: &str, why: &str) -> Result<()> {
    let r = protocol::send(&Request::TakeBack { id: id.trim().into(), said: said.trim().into(), why: why.trim().into(), by: String::new(), from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if !why.trim().is_empty() {
        println!("Taken back: \"{}\" is off the user's queue ({}). No session was told.", v["title"].as_str().unwrap_or(""), v["why"].as_str().unwrap_or(""));
        return Ok(());
    }
    let list = |k: &str| v[k].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
    let went = list("went_in");
    let went = if went.is_empty() { String::new() } else { format!(" It had gone in already to {went}.") };
    if v["own"] == true && said.trim().is_empty() {
        println!("Taken back: the tower's answer to {id} doesn't go in to {}. It is open again: decide it anew with `tower recommend {id}`, or it goes to the user.", list("taken_back"));
    } else {
        println!("Taken back: the answer to {id} doesn't go in to {}. Its card is open again.{went}", list("taken_back"));
    }
    Ok(())
}

/// `tower decisions`: what only the user can decide, in queue order.
/// `tower hold` and `tower unhold`.
fn hold_cmd(id: &str, words: &str, unhold: bool) -> Result<()> {
    let r = protocol::send(&Request::Hold { id: id.trim().into(), reason: words.trim().into(), unhold, by: String::new(), from: peers::caller() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    let title = v["title"].as_str().unwrap_or("");
    if unhold {
        println!("{id} waits for you again: {title}. It is counted and said once.");
    } else {
        let reason = v["hold"]["reason"].as_str().filter(|r| !r.is_empty()).map(|r| format!(" (\"{r}\")")).unwrap_or_default();
        let until: Vec<&str> = v["hold"]["until_prs"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        println!(
            "{id} is on hold{reason}: {title}. Not counted or said until it is updated{}, or `tower unhold {id}`.",
            if until.is_empty() { String::new() } else { format!(" or {} merges", until.join(" or ")) }
        );
    }
    Ok(())
}

fn decisions_cmd(space: Option<String>, as_json: bool, all: bool) -> Result<()> {
    let r = protocol::send(&Request::Decisions { space, all })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if as_json || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let rows = |key: &str| -> Vec<decisions::Decision> { v[key].as_array().into_iter().flatten().filter_map(|d| serde_json::from_value(d.clone()).ok()).collect() };
    let list = rows("decisions");
    if list.is_empty() {
        match v["space"].as_str() {
            Some(s) => println!("Nothing needs you in {s}."),
            None => println!("Nothing needs you."),
        }
    }
    for d in &list {
        println!("{}", d.row());
        for (i, o) in d.options.iter().enumerate() {
            println!("      {i}. {}{}{}", o.label, if o.pick { " (the tower's pick)" } else { "" }, if o.why.is_empty() { String::new() } else { format!(": {}", o.why) });
        }
    }
    if !list.is_empty() {
        println!("(tower answer <id> --choice <n> | --other \"<words>\"; tower dismiss <id>; tower hold <id> --reason \"<words>\"; a merge is its PR's Merge button)");
    }
    let held = rows("on_hold");
    if !held.is_empty() {
        println!("On hold (not counted, not said):");
        for d in &held {
            let reason = d.hold.as_ref().map(|h| if h.reason.is_empty() { "no reason given".to_string() } else { format!("\"{}\"", h.reason) }).unwrap_or_default();
            println!("{}  {:<10} {}  {}  [{reason}]", d.id, d.kind.word(), phone::ago(d.hold.as_ref().map(|h| h.since_ms).unwrap_or(d.last_ms)), d.title);
        }
        println!("(tower unhold <id>: it waits for you again)");
    }
    let closed = rows("closed");
    if !closed.is_empty() {
        println!("Closed lately:");
        for d in &closed {
            println!("{}  {:<10} {}  {}", d.id, d.state.word(), phone::ago(d.closed_ms.unwrap_or(d.last_ms)), d.title);
        }
    }
    Ok(())
}

fn queue_cmd(args: &[String]) -> Result<()> {
    let q = |action: &str, session: &str, text: String, id: Option<u64>, after: Vec<u64>| Request::Queue {
        action: action.into(),
        session: session.into(),
        text,
        id,
        after,
        start: vec![],
        tag: None,
        from: None,
    };
    let usage = "usage: tower queue <session> [--after <id>[,<id>]] [--agenda <id>] \"<instruction>\" | list | cancel <id> | retarget <id> <session> | force <id>";
    let req = match args.first().map(String::as_str) {
        Some("list") if args.len() == 1 => q("list", "", String::new(), None, vec![]),
        Some("cancel") if args.len() == 2 => q("cancel", "", String::new(), Some(queue_id(&args[1])?), vec![]),
        Some("force") if args.len() == 2 => q("force", "", String::new(), Some(queue_id(&args[1])?), vec![]),
        Some("retarget") if args.len() == 3 => q("retarget", &args[2], String::new(), Some(queue_id(&args[1])?), vec![]),
        Some(session) if args.len() >= 2 => {
            let mut rest = &args[1..];
            let mut after = vec![];
            let mut agenda_id = None;
            loop {
                match rest.first().map(String::as_str) {
                    Some("--agenda") if rest.len() >= 3 => {
                        agenda_id = Some(rest[1].clone());
                        rest = &rest[2..];
                    }
                    Some("--after") if rest.len() >= 3 => {
                        for id in rest[1].split(',').filter(|s| !s.is_empty()) {
                            after.push(queue_id(id)?);
                        }
                        rest = &rest[2..];
                    }
                    // One task, though it reads like several (the brain's guard lets it through).
                    Some("--whole") => rest = &rest[1..],
                    _ => break,
                }
            }
            let mut req = q("add", session, rest.join(" "), None, after);
            if let Request::Queue { tag, from, .. } = &mut req {
                *tag = Some(agenda::Tag { agenda: agenda_id, ..Default::default() });
                // Who is asking: the terminal this runs in, when it runs in Herdr.
                *from = peers::caller();
            }
            req
        }
        _ => bail!("{usage}"),
    };
    let action = match &req {
        Request::Queue { action, .. } => action.clone(),
        _ => unreachable!(),
    };
    let r = protocol::send(&req)?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    match action.as_str() {
        // One session writing to another: delivered, and nothing more happens.
        "add" if v["peer"] == true => println!(
            "{} {} ({}): the tower put your name on it.{}",
            if v["sent"] == true { "Message sent to" } else { "Message queued for" },
            v["session"].as_str().unwrap_or(""),
            v["name"].as_str().unwrap_or(""),
            if v["while_working"] == true {
                " It was typed in while that session works: it reads it when its turn ends."
            } else if v["sent"] == true {
                ""
            } else {
                " It goes in when that session stops working (or, once a Claude Code session has worked a long while, is typed in to be read when its turn ends); you are told only if it can't be delivered."
            }
        ),
        "add" if v["sent"] == true => println!(
            "Sent #{} to {} ({}): it was free. Watching it: you'll get a [watch] message when it stops working.{}",
            v["id"],
            v["session"].as_str().unwrap_or(""),
            v["name"].as_str().unwrap_or(""),
            agenda_said(&v)
        ),
        "force" => println!("#{} opens as soon as what it waits for is done, also with little room on the disk.", v["forced"]["id"]),
        "retarget" => println!("#{} now waits for {}.", v["retargeted"]["id"], v["retargeted"]["session"].as_str().unwrap_or("")),
        "add" => println!(
            "Queued #{} for {} ({}, {}): position {}. It goes in when the session stops working and is watched then; the brain hears \"[queue] delivered to {}\".{}",
            v["id"],
            v["session"].as_str().unwrap_or(""),
            v["name"].as_str().unwrap_or(""),
            v["status"].as_str().unwrap_or(""),
            v["position"],
            v["session"].as_str().unwrap_or(""),
            agenda_said(&v)
        ),
        "cancel" => println!("Cancelled #{}: {}", v["cancelled"]["id"], v["cancelled"]["text"].as_str().unwrap_or("")),
        _ => {
            let items: Vec<daemon::sendq::Item> = serde_json::from_value(v["items"].clone()).unwrap_or_default();
            if items.is_empty() {
                println!("Nothing queued.");
            }
            let status = |s: &str| hc::get(s).filter(|t| t["state"] == "live").map(|t| hc::status_word(&t).unwrap_or_default());
            for line in daemon::sendq::describe(&items, status) {
                println!("{line}");
            }
        }
    }
    Ok(())
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

/// Every agent, here and on each machine, in one list.
fn agents(all: bool) -> Result<()> {
    let (rows, errors) = agent_rows(all);
    if std::io::stdout().is_terminal() {
        for r in &rows {
            println!(
                "{:<12} {:<9} {:<12} {:<10} {}  {}",
                r["address"].as_str().unwrap_or(""),
                r["status"].as_str().unwrap_or("-"),
                r["agent"].as_str().unwrap_or(""),
                r["account"].as_str().unwrap_or("-"),
                r["folder"].as_str().unwrap_or(""),
                r["title"].as_str().unwrap_or("")
            );
            if let Some(line) = r["progress"]["line"].as_str() {
                println!("{:<12} {line}", "");
            }
            if let Some(line) = r["job"]["line"].as_str() {
                println!("{:<12} {line}", "");
            }
            for b in r["browsers"].as_array().into_iter().flatten() {
                if let Some(line) = b["line"].as_str() {
                    println!("{:<12} {line}", "");
                }
            }
        }
        for e in &errors {
            println!("! {}: {}", e["machine"].as_str().unwrap_or(""), e["error"].as_str().unwrap_or(""));
        }
    } else {
        print_json(&json!({ "agents": rows, "unreachable": errors }));
    }
    Ok(())
}

/// `tower agents`' rows (with each working session's `progress`), for the phone API.
pub fn agent_rows_for_phone() -> (Vec<Value>, Vec<Value>) {
    agent_rows(false)
}

/// `tower agents` as JSON (the phone API serves it too).
pub fn agents_value(all: bool) -> Value {
    let (rows, errors) = agent_rows(all);
    json!({ "agents": rows, "unreachable": errors })
}

fn agent_rows(all: bool) -> (Vec<Value>, Vec<Value>) {
    // The jobs and servers sessions left running, as the daemon last saw them.
    let state: Value = std::fs::read_to_string(config::ui_dir().join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let running = |address: &str| -> (Vec<running::Job>, Value) {
        let a = state["agents"].as_array().into_iter().flatten().find(|a| a["address"] == address);
        let jobs: Vec<running::Job> = a.and_then(|a| serde_json::from_value(a["jobs"].clone()).ok()).unwrap_or_default();
        (jobs, a.map(|a| a["servers"].clone()).filter(|s| s.is_array()).unwrap_or(json!([])))
    };
    let browsers = |address: &str| -> Value {
        state["agents"].as_array().into_iter().flatten().find(|a| a["address"] == address).map(|a| a["browsers"].clone()).filter(|b| b.is_array()).unwrap_or(json!([]))
    };
    // How its turn goes, while it works: its line said as of now.
    let progress = |address: &str, status: &Value| -> Value {
        let p = state["agents"].as_array().into_iter().flatten().find(|a| a["address"] == address).and_then(|a| serde_json::from_value::<progress::Progress>(a["progress"].clone()).ok());
        match p.filter(|_| status.as_str() == Some("working")) {
            Some(mut p) => {
                p.line = progress::line(&p, history::now_ms());
                serde_json::to_value(p).unwrap_or(Value::Null)
            }
            None => Value::Null,
        }
    };
    let mut rows = Vec::new();
    let mut errors = Vec::new();
    let mut lists = vec![(None, hc::list_on(None))];
    for m in hc::machines() {
        let l = hc::list_on(Some(&m));
        lists.push((Some(m), l));
    }
    for (machine, list) in lists {
        match list {
            Ok(list) => {
                for t in list {
                    let status = hc::status_word(&t);
                    let name = t["name"].as_str().unwrap_or("");
                    // The tower's own terminals (its brains, its voice) are no agents to steer.
                    if name == brain::VOICE_NAME || (machine.is_none() && brain::is_brain_name(name)) {
                        continue;
                    }
                    if status.is_none() && !all {
                        continue;
                    }
                    // `hc ls` has the reporting app (or else the program) as `agent`.
                    let app = hc::agent_app(&t).or_else(|| t["agent"].as_str().map(String::from));
                    let account = if machine.is_none() { accounts::of_address(t["address"].as_str().unwrap_or("")) } else { None };
                    let (jobs, servers) = if machine.is_none() { running(t["address"].as_str().unwrap_or("")) } else { (vec![], json!([])) };
                    rows.push(json!({
                        "address": t["address"],
                        "account": account,
                        "machine": machine.clone().unwrap_or_else(|| "this mac".into()),
                        "name": hc::name(&t),
                        "spoken": hc::spoken_name(&t),
                        "agent": app.or_else(|| t["foreground"]["argv"][0].as_str().map(String::from)),
                        "status": status,
                        "doing": t["status"]["msg"],
                        "title": t["title"],
                        "folder": t["foreground"]["cwd"].as_str().or(t["cwd"].as_str()),
                        "where": t["labels"].get("where").unwrap_or(&t["where"]),
                        // Its turn may be done while a job it started runs: shown, with every job and server.
                        "job": running::shown(&jobs, history::now_ms()),
                        "jobs": jobs,
                        "servers": servers,
                        // A browser it uses now: Chrome, the built-in one, a headless one (the latest first).
                        "browsers": if machine.is_none() { browsers(t["address"].as_str().unwrap_or("")) } else { json!([]) },
                        // How its turn goes while it works (`progress`): step N of M, the call at work, time in, last update.
                        "progress": if machine.is_none() { progress(t["address"].as_str().unwrap_or(""), &json!(status)) } else { Value::Null },
                    }));
                }
            }
            Err(e) => errors.push(json!({ "machine": machine, "error": format!("{e:#}") })),
        }
    }
    (rows, errors)
}

/// `tower start`: a Claude Code session on an account, through `cca <account>`.
#[allow(clippy::too_many_arguments)]
fn start(
    account: Option<&str>,
    name: &str,
    cwd: Option<String>,
    on: Option<&str>,
    space: Option<&spaces::Asked>,
    no_watch: bool,
    tag: Option<agenda::Tag>,
    task: &str,
    no_worktree: bool,
    keep_act: bool,
    force: bool,
    needs_mcp: &[String],
    runs: &config::RunsOn,
) -> Result<()> {
    // `tower` and `tower-…` are the towers' own terminals: a session called so would be taken for one.
    if let Some(why) = brain::not_a_sessions_name(name) {
        bail!("{why}");
    }
    // What it settles by itself, and why: it asks nothing, and says so afterwards (`assumed`).
    let asked_account = account.map(str::trim).filter(|a| !a.is_empty()).map(String::from);
    // The space first: it may say which machine the session runs on. One
    // that doesn't exist yet is made below; of several, the closest is taken.
    // (And the space the window shows, to give it back: whichever it is, the planner's own too.)
    let (spaces, shown) = if space.is_some() || on.is_none() { spaces::windows_shown_open().unwrap_or_default() } else { (vec![], None) };
    let mut notes: Vec<String> = vec![];
    // None named: the space of whoever runs it (a space's tower: its own,
    // never the one the window happens to show), else the window's.
    let home = match (space, on) {
        (None, None) => home::home(&spaces.iter().map(|w| w.name.clone()).collect::<Vec<_>>()),
        _ => None,
    };
    // Exactly that space: one only like it is never taken, and one Herdr
    // closed (its last tab ended) is made again, never the window's instead.
    let home_asked = home.as_ref().map(|h| spaces::Asked { name: h.space.clone(), new: true });
    let space = space.or(home_asked.as_ref());
    let mut space_why = "the one the window shows: none was named".to_string();
    let (target, new_space) = match space {
        Some(want) => match spaces::best_window(want, &spaces) {
            spaces::Placing::One(w) | spaces::Placing::Closest(w, _) if want.new && !w.name.eq_ignore_ascii_case(want.name.trim()) => {
                space_why = match &home {
                    Some(h) => format!("{} (made again: Herdr had closed it)", h.why),
                    None => "made: a new space was asked for".into(),
                };
                (None, Some(want.name.trim().to_string()))
            }
            spaces::Placing::One(w) => {
                space_why = match &home {
                    Some(h) => h.why.clone(),
                    None if w.name.eq_ignore_ascii_case(want.name.trim()) => "as asked".into(),
                    None => format!("the one \"{}\" names", want.name.trim()),
                };
                (Some(w.clone()), None)
            }
            spaces::Placing::Closest(w, others) => {
                notes.push(format!("\"{}\" matched several spaces ({}): took \"{}\"", want.name, others.join(", "), w.name));
                space_why = format!("the closest to \"{}\" (it also matched {})", want.name.trim(), others.join(", "));
                (Some(w.clone()), None)
            }
            spaces::Placing::New(name) => {
                space_why = match &home {
                    Some(h) => format!("{} (made again: Herdr had closed it)", h.why),
                    None => "made: no space had that name".into(),
                };
                (None, Some(name))
            }
        },
        None => (None, None),
    };
    let machine: Option<String> = match (on, target.as_ref().and_then(|t| t.machine.clone())) {
        (Some(m), Some(sm)) if m != sm => bail!("space \"{}\" runs on {sm}, not {m}", target.as_ref().map(|t| t.name.as_str()).unwrap_or("")),
        (Some(m), _) => Some(m.to_string()),
        (None, sm) => sm,
    };
    let on = machine.as_deref();
    let (known, cca) = match on {
        None => (accounts::list()?, accounts::cca_bin().map(|p| p.to_string_lossy().into_owned())),
        Some(m) => {
            let l = accounts::list_on(m);
            let cca = if l.is_empty() { None } else { Some("cca".to_string()) };
            (l, cca)
        }
    };
    let mut account = accounts::resolve(account, &known)?;
    let mut account_why = match (&account, &asked_account) {
        (None, _) => "none: no accounts are known here, so it runs plain claude".to_string(),
        (Some(a), Some(asked)) if a.eq_ignore_ascii_case(asked) => "as asked".to_string(),
        (Some(_), Some(asked)) => format!("what \"{asked}\" names"),
        (Some(_), None) => "the default one: none was named".to_string(),
    };
    let mut folder_why = match (&cwd, on) {
        (Some(_), _) => "as asked".to_string(),
        (None, Some(m)) => format!("{m}'s home: none was named"),
        (None, None) => "the folder the command ran in: none was named".to_string(),
    };
    // `~` in --cwd, as a shell would have it.
    let cwd = cwd.map(|c| match c.strip_prefix("~/") {
        Some(rest) if on.is_none() => dirs::home_dir().unwrap_or_default().join(rest).to_string_lossy().into_owned(),
        _ => c,
    });
    // A folder that isn't there is a project's name ("sandbox", or a guessed
    // path): take the best-matching project folder and say so, never stop.
    let mut chosen: Option<(String, Vec<String>)> = None;
    let cwd = match cwd {
        Some(c) if on.is_none() && !std::path::Path::new(&c).is_dir() => match projects::best(&c) {
            Some((m, others)) => {
                let others: Vec<String> = others.into_iter().map(|o| o.folder).collect();
                notes.push(format!(
                    "no folder {c}: took {}, the best match{}",
                    m.folder,
                    if others.is_empty() { String::new() } else { format!(" (also close: {})", others.join(", ")) }
                ));
                folder_why = format!("the best match for \"{c}\"{}", if others.is_empty() { String::new() } else { format!(" (also close: {})", others.join(", ")) });
                chosen = Some((m.folder.clone(), others));
                Some(m.path.to_string_lossy().into_owned())
            }
            None => bail!("no folder {c}, and no project folder fits that name under {}", projects::roots().iter().map(|r| r.display().to_string()).collect::<Vec<_>>().join(", ")),
        },
        c => c,
    };
    // A session opened for a mission (a space with a goal, or one `tower
    // launch` made, that isn't standing) works in that space's git worktree
    // of its repo, with a dev port of its own (see `worktrees`). Not in a
    // space with no goal, not on another machine, not in a folder that is no
    // git checkout.
    let space_name = target.as_ref().map(|t| t.name.clone()).or_else(|| new_space.clone());
    // A bug space's room: one more Claude process there (a reviewer, a fix,
    // a helper) waits for bug work's process cap and for memory, as its
    // tower does (`findings::hold_for_space`), unless --force.
    if !force
        && let Some(sp) = &space_name
        && let Some(why) = findings::hold_for_space(sp)
    {
        bail!("not started: {sp} is a bug space and {why}; it waits for room (a bug space closing, memory easing), or --force starts it anyway");
    }
    // A step on a drive's note that isn't the tower's to hand out, or the user stopped the space: no session for it.
    if !task.trim().is_empty() && protocol::is_running() {
        let tag = agenda::Tag { space: space_name.clone(), ..Default::default() };
        ok(Request::Queue { action: "may".into(), session: String::new(), text: task.to_string(), id: None, after: vec![], start: vec![], tag: Some(tag), from: peers::caller() })?;
    }
    let project = cwd.clone();
    let mut made: Option<worktrees::Made> = None;
    let mut port: Option<u16> = None;
    let mut cwd = cwd;
    if let Some(sp) = space_name.as_deref().filter(|_| on.is_none() && !no_worktree) {
        let rules = config::Config::load().map(|c| c.spaces).unwrap_or_default();
        let folder = cwd.clone().or_else(|| target.as_ref().map(|t| t.folder.clone()).filter(|f| !f.is_empty()));
        if let Some(folder) = folder.filter(|_| rules.worktrees && missions::is_mission(sp)) {
            match worktrees::ensure(std::path::Path::new(&folder), sp) {
                Ok(Some(m)) => {
                    port = worktrees::pick_port(&rules.port_range, &worktrees::handed_ports());
                    notes.push(format!(
                        "it works in {} worktree of {} at {} (branch {}){}",
                        if m.fresh { "a fresh" } else { "the space's" },
                        m.place.repo,
                        m.place.path,
                        m.place.branch,
                        port.map(|p| format!(", with port {p} for a dev server")).unwrap_or_default()
                    ));
                    // Remembered with the space before the session opens: closing the space finds it either way.
                    if worktrees::place(std::path::Path::new(&m.place.repo), sp).path == m.place.path {
                        missions::opened(sp, Some(&m.place));
                    }
                    cwd = Some(m.cwd.clone());
                    made = Some(m);
                }
                Ok(None) => {}
                Err(e) => notes.push(format!("no worktree ({e:#}): it works in {folder} itself")),
            }
        }
    }
    // Where it works and its port are said after its task.
    let first = match (made.as_ref().map(|m| worktrees::briefing(m, port)), task.trim().is_empty()) {
        (Some(b), false) => format!("{task}\n\n{b}"),
        (Some(b), true) => b,
        (None, _) => task.to_string(),
    };
    // The MCP servers its task needs (`--needs-mcp`, and the services its words name): an
    // account that has them connected, unless one was asked for; what none has is said.
    let want = mcps::Want { needs: &[], asked: asked_account.as_ref().and(account.as_deref()), fallback: account.as_deref(), folder: cwd.as_deref() };
    let mcp = mcp_route(&want, needs_mcp, task, on, &known, &mcps::load(), mcps::current, &|a| !failover::usable(a));
    if let Some((c, _)) = &mcp {
        if c.moved {
            account = Some(c.account.clone());
            account_why = c.why.clone();
        } else if !c.why.is_empty() {
            account_why = format!("{account_why}; {}", c.why);
        }
        notes.extend(c.notes.iter().cloned());
    }
    let cca = cca.unwrap_or_else(|| "cca".into());
    // Its task list on, unless turned off (`[sessions] todo_tools`): its progress shows as step N of M.
    let todo_tools = config::todo_tools();
    // Its advisor (`[sessions] advisor`, fable unless set): as `/advisor fable` in it.
    let advisor = config::advisor();
    let how = accounts::Start { name, cwd: cwd.as_deref(), on, task: &first, account: account.as_deref(), cca: &cca, todo_tools, advisor: advisor.as_deref(), model: runs.model.as_deref(), effort: runs.effort.as_deref() };
    let opened = (|| -> Result<(String, Option<String>)> {
        Ok(match (&target, &new_space) {
            (Some(sp), _) => (start_in_space(sp, &how, shown.as_ref())?, Some(sp.name.clone())),
            (None, Some(name)) => {
                notes.push(format!("made the space \"{name}\""));
                // In a worktree: the space opens on a home tab beside its worktrees, so
                // Herdr shows it as a space of its own, never nested under the repo's.
                let home = made.as_ref().filter(|_| on.is_none()).and_then(|m| worktrees::home_of(&m.place.path));
                let address = match home {
                    Some(home) => new_space_at_home(name, &home, &how, shown.as_ref())?,
                    None => new_space_with(name, &how, shown.as_ref())?,
                };
                (address, Some(name.clone()))
            }
            (None, None) => {
                let args = accounts::hc_run_args(&how);
                let refs: Vec<&str> = args.iter().map(String::as_str).collect();
                let out = hc::run(&refs)?;
                if out.code != 0 {
                    bail!("hc run: {}{}", out.stderr.trim(), out.stdout.trim());
                }
                let v: Value = serde_json::from_str(out.stdout.trim()).unwrap_or_default();
                let address = v["address"].as_str().or_else(|| v["terminal"]["address"].as_str()).map(String::from).unwrap_or_else(|| name.to_string());
                let address = match on {
                    Some(m) if !address.contains('/') => format!("{m}/{address}"),
                    _ => address,
                };
                // The voice puts it in a tab of the space the window shows; say which.
                let placed = placed_space(&address);
                (address, placed)
            }
        })
    })();
    // No session: the worktree made for it is taken back (nothing is lost:
    // it was made a moment ago), so nothing is left with no session in it.
    let (address, placed) = match opened {
        Ok(o) => o,
        Err(e) => {
            let Some(m) = made.as_ref().filter(|m| m.fresh) else { return Err(e) };
            let undone = match worktrees::take_back(&m.place, m.branch_made) {
                worktrees::Removal::Removed | worktrees::Removal::Gone => {
                    if let Some(sp) = space_name.as_deref() {
                        missions::forget_worktree(sp, &m.place.path);
                    }
                    format!("the worktree made for it ({}) was taken back", m.place.path)
                }
                worktrees::Removal::Kept(why) => format!("the worktree made for it ({}) stays: {why}", m.place.path),
            };
            return Err(e.context(format!("no session opened, and {undone}")));
        }
    };
    // What it was given stays on its terminal, and its space is a mission the tower knows (open again, if it was closed).
    worktrees::label(&address, made.as_ref().map(|m| &m.place), port);
    if space.is_some()
        && let Some(sp) = &placed
    {
        missions::opened(sp, None);
    }
    let on_account = account.as_deref().map(|a| format!(" on the {a} account")).unwrap_or_default();
    let in_space = match &placed {
        Some(sp) => format!(" in space \"{sp}\""),
        None => " (not in a space yet: no Herdr window, or the voice isn't running)".into(),
    };
    let watched = !no_watch
        && protocol::send(&Request::Watch { terminal: address.clone(), note: task.to_string(), account: account.clone() })
            .is_ok_and(|r| r.ok);
    if !watched && !task.is_empty() {
        // No voice running (or no watch wanted): keep the job in the history all the same.
        history::job_start_on(&address, task, account.clone());
    }
    // Into the agenda ledger, with an id later instructions can wait for (`after`).
    let tracked = match tag {
        Some(mut tag) if !task.trim().is_empty() && protocol::is_running() => {
            tag.space = placed.clone();
            // What a space's tower opens it for is a step of its (`drive`).
            let _ = protocol::send(&Request::Queue { action: "step".into(), session: address.clone(), text: task.to_string(), id: None, after: vec![], start: vec![], tag: Some(tag.clone()), from: peers::caller() });
            // The project is the repo, not the space's worktree of it.
            tag.project = project.clone().or_else(|| cwd.clone()).unwrap_or_default();
            protocol::send(&Request::Queue {
                action: "track".into(),
                session: address.clone(),
                text: task.to_string(),
                id: None,
                after: vec![],
                start: vec![],
                tag: Some(tag),
                from: None,
            })
            .ok()
            .filter(|r| r.ok)
            .and_then(|r| r.state)
        }
        _ => None,
    };
    let tracked = tracked.unwrap_or_default();
    // A new session in a space with others: they're introduced to each other (once it settles).
    if protocol::is_running() {
        let _ = protocol::send(&Request::Introduce { action: "kick".into(), space: String::new(), dry_run: false });
    }
    let given = made.as_ref().map(|m| m.place.clone());
    // What was settled without asking, for the receipt and for `tower undo`.
    let folder = project.clone().or_else(|| on.is_none().then(|| std::env::current_dir().ok().map(|d| d.to_string_lossy().into_owned())).flatten());
    let mut assumed = json!({
        "account": account, "account_why": account_why,
        "model": runs.says(), "model_why": runs.why,
        "folder": folder, "folder_why": folder_why,
        "worktree": given.as_ref().map(|p| p.path.clone()),
        "worktree_why": match &made {
            Some(m) if m.fresh => format!("made for this space, on the branch {}", m.place.branch),
            Some(m) => format!("this space's worktree of the repo, which was there already (branch {})", m.place.branch),
            None => "none: it works in the folder itself".to_string(),
        },
        "space": placed, "space_why": if placed.is_some() { space_why } else { "none: no Herdr window shows one".to_string() },
        "name": name, "name_why": "as asked",
    });
    if let Some((c, needs)) = &mcp {
        assumed["mcp_needs"] = json!(needs);
        assumed["mcp_notes"] = json!(c.notes);
    }
    // Which terminal it is: an address can come back for another one.
    let made_ms = hc::get(&address).and_then(|t| hc::created_ms(&t));
    let act = match keep_act && protocol::is_running() {
        true => {
            let opened = acts::Opened {
                address: address.clone(),
                name: name.to_string(),
                created_ms: made_ms,
                worktree: given.clone(),
                fresh: made.as_ref().is_some_and(|m| m.fresh),
                first: first.clone(),
                task: tracked["task"].as_str().map(String::from),
                more: None,
            };
            let what = json!({ "kind": "start", "space": placed, "space_made": new_space.is_some(), "sessions": [opened], "assumed": assumed });
            protocol::send(&Request::Act { action: "record".into(), id: None, force: false, act: Some(what), from: peers::caller() })
                .ok()
                .filter(|r| r.ok)
                .and_then(|r| r.state)
                .and_then(|v| v["id"].as_str().map(String::from))
        }
        false => None,
    };
    if std::io::stdout().is_terminal() {
        println!(
            "Started {name} as {address}{in_space}{on_account}.{}{}{}{}",
            notes.iter().map(|n| format!(" {}{}.", n[..1].to_uppercase(), &n[1..])).collect::<String>(),
            if watched { " Watching it: you'll get a [watch] message when it stops working. End your turn now." } else { "" },
            agenda_said(&tracked),
            act.as_deref().map(|id| format!(" To take it back: tower undo {id}.")).unwrap_or_default()
        );
    } else {
        let mut v = json!({
            "address": address, "name": name, "space": placed, "account": account, "watching": watched,
            "queue_id": tracked["id"], "agenda": tracked["agenda"], "task": tracked["task"],
            "assumed": assumed, "act": act,
        });
        if new_space.is_some() {
            v["space_made"] = json!(true);
        }
        if let Some(ms) = made_ms {
            v["created_ms"] = json!(ms);
        }
        if let Some(p) = &given {
            v["worktree"] = json!(p.path);
            v["branch"] = json!(p.branch);
            v["repo"] = json!(p.repo);
            v["worktree_fresh"] = json!(made.as_ref().is_some_and(|m| m.fresh));
        }
        if let Some(p) = port {
            v["port"] = json!(p);
        }
        if let Some((folder, others)) = chosen {
            v["folder"] = json!(folder);
            v["other_folders"] = json!(others);
        }
        if !notes.is_empty() {
            v["chose"] = json!(notes.join("; "));
        }
        print_json(&v);
    }
    Ok(())
}

/// " Agenda a3, task a3.2." when the answer says where its task went.
fn agenda_said(v: &Value) -> String {
    match (v["agenda"].as_str(), v["task"].as_str()) {
        (Some(a), Some(t)) => format!(" Agenda {a}, task {t}."),
        _ => String::new(),
    }
}

/// `tower job done|failed <t>`: the brain's word moves the session's agenda task too.
fn agenda_judged(terminal: &str, ok: bool, text: &str) {
    let session = hc::get(terminal).and_then(|t| t["address"].as_str().map(String::from)).unwrap_or_else(|| terminal.to_string());
    let cmd = agenda::Cmd { action: "judge".into(), session, ok, text: text.into(), ..Default::default() };
    let v = match agenda_do(&cmd) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("tower: the agenda ledger: {e:#}");
            return;
        }
    };
    if let Some(t) = v["task"].as_str() {
        let title = v["title"].as_str().filter(|s| !s.trim().is_empty()).map(|s| format!(" ({})", agenda::clip(s, 80))).unwrap_or_default();
        match v["already"].as_str() {
            // Its own turn's end settled it: the verdict changes nothing.
            Some(state) => println!("Agenda task {t}{title}: the turn this is about; it was {state} already at its turn's end, so nothing changed."),
            None => println!("Agenda task {t}{title} is {}: the task its last turn answered.", if ok { "verified" } else { "failed" }),
        }
        let open: Vec<&str> = v["still_open"].as_array().into_iter().flatten().filter_map(|s| s.as_str()).collect();
        if !open.is_empty() {
            println!("Still open on that session, untouched: {}.", open.join("; "));
        }
    }
    // It failed a moment ago and the tower sent it once more by itself: this word is about the try before.
    if let Some(t) = v["retried"].as_str() {
        println!("Agenda task {t} failed before, and the tower sent it once more by itself: it is on its way again. Nothing to do; if it fails again, the tower asks the user.");
    }
    // The request is finished: its one receipt is due (the brain's own words say it when the tower tells everything).
    if let Some(a) = v["agenda_done"].as_str().filter(|_| tell::level().quiet()) {
        println!("That was the last of {a}: the request is finished. Give its receipt once: tower receipt --agenda {a} \"<one line: what was done>\"");
    }
}

/// A `tower agenda` command: by the voice's ledger when it runs, else on the file.
fn agenda_do(cmd: &agenda::Cmd) -> Result<Value> {
    if protocol::is_running() {
        let r = protocol::send(&Request::Agenda { ledger: cmd.clone() })?;
        if !r.ok {
            bail!("{}", r.error.unwrap_or_default());
        }
        return Ok(r.state.unwrap_or_default());
    }
    if cmd.action == "requeue" {
        bail!("requeue needs the voice running (`tower up`): it goes through the send queue");
    }
    let path = agenda::path();
    let mut l = agenda::Ledger::load_from(&path);
    let acted = agenda::act(&mut l, cmd, &agenda::Heard::default(), history::now_ms())?;
    if acted.changed {
        l.save_to(&path)?;
    }
    let mut v = acted.value;
    if !acted.cancel.is_empty() {
        v["not_cancelled"] = json!(acted
            .cancel
            .iter()
            .map(|id| format!("#{id}: the voice isn't running; `tower queue cancel {id}` once it is"))
            .collect::<Vec<_>>());
    }
    Ok(v)
}

/// `tower reopen [list|go|forget] [<space>…] [--dry-run]`.
fn job_running(action: &str, what: &str, pid: Option<u32>, until: &str, minutes: Option<u64>, session: Option<&str>) -> Result<()> {
    // One look at a session now, without the daemon (it reads only).
    if action == "look" {
        print_json(&daemon::running::look_at(what.trim())?);
        return Ok(());
    }
    if !protocol::is_running() {
        bail!("the tower's voice isn't running (tower up): it keeps the jobs");
    }
    let terminal = session.map(String::from).or_else(peers::caller).unwrap_or_default();
    let r = protocol::send(&Request::JobRunning { terminal, action: action.into(), what: what.into(), pid, until: until.into(), minutes })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    print_json(&r.state.unwrap_or_default());
    Ok(())
}

/// `tower progress [<session> [question]]`.
fn progress_cmd(session: Option<&str>, question: &str, by: &str, json_out: bool) -> Result<()> {
    let plain = json_out || !std::io::stdout().is_terminal();
    let Some(session) = session.map(str::trim).filter(|s| !s.is_empty()) else {
        // Every working session's line, as the daemon last read them.
        let (rows, _) = agent_rows(false);
        let working: Vec<Value> = rows.into_iter().filter(|r| !r["progress"].is_null()).map(|r| json!({ "session": r["address"], "name": r["spoken"], "where": r["where"], "progress": r["progress"] })).collect();
        if plain {
            print_json(&json!({ "working": working }));
        } else if working.is_empty() {
            println!("No session is working now.");
        } else {
            for w in &working {
                println!("{:<6} {:<24} {}", w["session"].as_str().unwrap_or(""), w["name"].as_str().unwrap_or(""), w["progress"]["line"].as_str().unwrap_or(""));
            }
        }
        return Ok(());
    };
    if !protocol::is_running() {
        bail!("the tower's voice isn't running (tower up): it asks the sessions");
    }
    let r = protocol::send(&Request::Progress { session: session.into(), question: question.into(), by: by.into() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if plain {
        print_json(&v);
    } else {
        println!("{} {} ({})", v["session"].as_str().unwrap_or(""), v["name"].as_str().unwrap_or(""), v["status"].as_str().unwrap_or(""));
        if let Some(line) = v["progress"]["line"].as_str() {
            println!("  {line}");
        }
        println!();
        println!("{}", v["answer"].as_str().unwrap_or(""));
        let how = match (v["via"].as_str(), v["why"].as_str()) {
            (Some("btw"), _) => "asked aside with /btw: its turn went on".to_string(),
            (_, Some(why)) => format!("from its transcript: {why}"),
            _ => "from its transcript".to_string(),
        };
        println!("({how})");
    }
    Ok(())
}

fn failover_cmd(action: &str, target: &str, to: &str, json_out: bool) -> Result<()> {
    if !protocol::is_running() {
        bail!("the tower's voice isn't running (tower up): it moves sessions between accounts");
    }
    if action == "move" && target.trim().is_empty() {
        bail!("tower failover move <session> [--to <account>]");
    }
    let r = protocol::send(&Request::Failover { action: action.into(), target: target.into(), account: to.into() })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if json_out || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    match action {
        "move" => println!("Moving {} from the {} account to {}: its conversation resumes in its own terminal.", s(&v, "moving"), s(&v, "from"), s(&v, "to")),
        "clear" => println!("Every account has usage again: forgot {} found out of usage; {} session(s) waiting for one go on.", v["forgot_out"], v["going_on"]),
        _ => {
            for a in v["accounts"].as_array().into_iter().flatten() {
                let out = match (a["out_until"].as_str(), a["back"]["at"].as_str()) {
                    (Some(u), _) => format!("out of usage until {u}"),
                    (None, Some(at)) => failover::said_back(at, &s(&a["back"], "by")),
                    (None, None) => "has usage".to_string(),
                };
                println!("{} ({}): {out}", s(a, "name"), s(a, "email"));
            }
            for w in v["waiting"].as_array().into_iter().flatten() {
                println!("Waiting for an account: {} ({}) on {}", s(w, "name"), s(w, "address"), s(w, "account"));
            }
            for m in v["moves"].as_array().into_iter().flatten().rev().take(10) {
                let when = phone::ago(m["at_ms"].as_u64().unwrap_or(0));
                match s(m, "how").as_str() {
                    "moved" => println!("{when}: {} ({}) moved from {} to {}", s(m, "name"), s(m, "address"), s(m, "from"), s(m, "to")),
                    _ => println!("{when}: {} ({}) couldn't move from {} to {}: {}", s(m, "name"), s(m, "address"), s(m, "from"), s(m, "to"), s(m, "why")),
                }
            }
        }
    }
    Ok(())
}

fn reopen_cmd(action: &str, spaces: &[String], dry_run: bool, json_out: bool) -> Result<()> {
    if !protocol::is_running() {
        bail!("the tower's voice isn't running (tower up): it keeps what was open");
    }
    let r = protocol::send(&Request::Reopen { action: action.into(), spaces: spaces.to_vec(), dry_run })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if json_out || !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let s = |v: &Value, k: &str| v[k].as_str().unwrap_or("").to_string();
    match action {
        "list" | "ls" | "" => {
            let lost = v["lost"].as_array().cloned().unwrap_or_default();
            if lost.is_empty() {
                println!("Nothing a restart closed is waiting: {} session(s) open now are kept in case one does.", v["open"]);
            }
            let mut last = String::new();
            for k in &lost {
                if s(k, "space") != last {
                    last = s(k, "space");
                    println!("{last}:");
                }
                println!("  {} ({}, {}), last seen {}", s(k, "name"), s(k, "app"), s(k, "folder"), phone::ago(k["seen_ms"].as_u64().unwrap_or(0)));
            }
            if !lost.is_empty() {
                println!("tower reopen go [<space>…] puts them back; tower reopen forget lets them go.");
            }
            for k in v["reopening"].as_array().into_iter().flatten() {
                println!("Reopening {} in {} ({}): not seen back yet.", s(k, "name"), s(k, "space"), s(k, "address"));
            }
        }
        _ if v["forgot"].is_number() => println!("{} {} session(s): the tower stops offering them.", if dry_run { "Would forget" } else { "Forgot" }, v["forgot"]),
        _ if dry_run => {
            for st in v["steps"].as_array().into_iter().flatten() {
                let step = &st["step"];
                let how = match step["how"].as_str().unwrap_or("") {
                    "typed" => format!("typed into its terminal {}: {}", s(step, "terminal"), s(step, "line")),
                    "tab" => format!("a new tab \"{}\" in its space, in {}", s(step, "tab"), s(step, "folder")),
                    "space" => format!("the space made again (in {}), its tab \"{}\"", s(step, "folder"), s(step, "tab")),
                    _ => format!("not: {}", s(step, "why")),
                };
                println!("{} in {}: {how}", s(st, "name"), s(st, "space"));
            }
            if v["brain"].is_string() {
                println!("The tower's own brain isn't running: it would start again.");
            }
            println!("(dry run: nothing opened)");
        }
        _ => {
            for d in v["reopened"].as_array().into_iter().flatten() {
                match s(d, "how").as_str() {
                    "failed" => println!("{} in {}: not reopened: {}", s(d, "name"), s(d, "space"), s(d, "why")),
                    how => println!("{} in {}: resumed as {} ({how}).", s(d, "name"), s(d, "space"), s(d, "address")),
                }
            }
            if v["brain"].is_string() {
                println!("The tower's own brain is starting again.");
            }
        }
    }
    Ok(())
}

/// `tower introduce [<space>] [--dry-run]`.
fn introduce_cmd(space: &str, dry_run: bool) -> Result<()> {
    if !protocol::is_running() {
        bail!("the tower's voice isn't running (tower up): it keeps what was introduced");
    }
    let action = if space.trim().is_empty() { "status" } else { "run" };
    let r = protocol::send(&Request::Introduce { action: action.into(), space: space.trim().into(), dry_run })?;
    if !r.ok {
        bail!("{}", r.error.unwrap_or_default());
    }
    let v = r.state.unwrap_or_default();
    if !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    if action == "status" {
        if v["enabled"] == false {
            println!("Introducing sessions is off ([sessions] introduce = false in config.toml).");
        }
        let spaces = v["spaces"].as_array().cloned().unwrap_or_default();
        if spaces.is_empty() {
            println!("No Claude sessions in any space.");
        }
        for sp in spaces {
            let names: Vec<String> = sp["sessions"]
                .as_array()
                .map(|a| a.iter().map(|m| format!("{} ({})", m["name"].as_str().unwrap_or(""), m["address"].as_str().unwrap_or(""))).collect())
                .unwrap_or_default();
            let when = match sp["introduced_ms"].as_u64() {
                Some(t) if t > 0 => format!("introduced {}", phone::ago(t)),
                _ => "never introduced".into(),
            };
            let note = if names.len() < 2 { "alone".to_string() } else if sp["up_to_date"] == true { when } else { format!("{when}; changed since") };
            println!("{}: {} ({note})", sp["space"].as_str().unwrap_or(""), names.join(", "));
        }
        return Ok(());
    }
    if dry_run {
        for m in v["messages"].as_array().cloned().unwrap_or_default() {
            println!("── to {} ({}):\n{}\n", m["name"].as_str().unwrap_or(""), m["to"].as_str().unwrap_or(""), m["text"].as_str().unwrap_or(""));
        }
        println!("(dry run: nothing sent; `tower introduce {}` sends it)", v["space"].as_str().unwrap_or(space));
        return Ok(());
    }
    for m in v["sent"].as_array().cloned().unwrap_or_default() {
        match m["error"].as_str() {
            Some(e) => println!("{} ({}): not queued: {e}", m["name"].as_str().unwrap_or(""), m["to"].as_str().unwrap_or("")),
            None => println!(
                "{} ({}): {} (#{})",
                m["name"].as_str().unwrap_or(""),
                m["to"].as_str().unwrap_or(""),
                if m["sent"] == true { "sent" } else { "queued until it's free" },
                m["queue_id"]
            ),
        }
    }
    Ok(())
}

/// `tower agenda …`.
fn agenda_cmd(action: &str, args: &[String], all: bool, force: bool, title: Option<String>, space: Vec<String>) -> Result<()> {
    let action = match action {
        "ls" => "list",
        "open" => "new",
        "drop" => "abandon",
        a => a,
    };
    let mut c = agenda::Cmd { action: action.into(), all, force, title: title.unwrap_or_default(), spaces: space, ..Default::default() };
    let need = |what: &str| -> Result<String> {
        match args.first() {
            Some(t) => Ok(t.clone()),
            None => bail!("tower agenda {action} <{what}> (`tower agenda` lists them)"),
        }
    };
    match action {
        "list" | "tasks" => {}
        "show" | "close" | "abandon" | "verify" | "fail" | "forget" => {
            c.target = need("agenda or task")?;
            c.text = args[1..].join(" ");
        }
        "requeue" => {
            c.target = need("task")?;
            c.session = args.get(1).cloned().unwrap_or_default();
            c.text = args.get(2..).map(|r| r.join(" ")).unwrap_or_default();
        }
        "move" => {
            c.target = need("task")?;
            c.text = args.get(1).cloned().unwrap_or_default();
            if c.text.trim().is_empty() {
                bail!("tower agenda move <task> <agenda|new>: the agenda it goes to (`a3`), or `new` for one of its own");
            }
        }
        "new" => c.text = args.join(" "),
        other => bail!("tower agenda {other}: use list, tasks, show, new, close, abandon, verify, fail, requeue, move or forget"),
    }
    let v = agenda_do(&c)?;
    if !std::io::stdout().is_terminal() {
        print_json(&v);
        return Ok(());
    }
    let agendas = |key: &str| -> Vec<agenda::Agenda> { serde_json::from_value(v[key].clone()).unwrap_or_default() };
    match action {
        "list" => {
            let list = agendas("agendas");
            if list.is_empty() {
                println!("{}", if all { "No agendas yet." } else { "No open agendas: everything the user asked for is done, closed or dropped." });
            }
            for a in &list {
                print!("{}", agenda::render(a, false));
            }
        }
        "tasks" => {
            let rows = v["tasks"].as_array().cloned().unwrap_or_default();
            if rows.is_empty() {
                println!("Nothing unfinished.");
            }
            for r in rows {
                let t: agenda::Task = serde_json::from_value(r["task"].clone()).unwrap_or_default();
                let why = match t.state {
                    agenda::TaskState::Blocked => t.question.clone(),
                    agenda::TaskState::DoneClaimed => format!("said: {}", t.said),
                    _ => t.why.clone(),
                };
                println!(
                    "{} {:<12} {} on {} ({}): \"{}\"{}",
                    t.id,
                    t.state.word(),
                    t.title,
                    if t.name.is_empty() { t.session.clone() } else { format!("{} {}", t.name, t.session) },
                    r["agenda"].as_str().unwrap_or(""),
                    agenda::clip(r["words"].as_str().unwrap_or(""), 80),
                    if why.is_empty() { String::new() } else { format!(": {}", agenda::clip(&why, 140)) }
                );
            }
        }
        "show" => match serde_json::from_value::<agenda::Agenda>(v["agenda"].clone()) {
            Ok(a) => print!("{}", agenda::render(&a, true)),
            Err(_) => println!("Nothing to show."),
        },
        "new" => println!("Opened {}: \"{}\". Hand out its tasks with --agenda {}.", v["id"].as_str().unwrap_or(""), v["words"].as_str().unwrap_or(""), v["id"].as_str().unwrap_or("")),
        "close" => {
            println!("Closed {}.", v["closed"].as_str().unwrap_or(""));
            list_line("Abandoned with it", &v["abandoned"]);
            list_line("Cancelled in the queue", &v["cancelled"]);
        }
        "abandon" => {
            list_line("Abandoned", &v["abandoned"]);
            list_line("Cancelled in the queue", &v["cancelled"]);
        }
        "verify" | "fail" => list_line(if action == "verify" { "Verified" } else { "Failed" }, &v["moved"]),
        "forget" => println!("Forgot {}: it is out of the ledger (the record keeps what was said).", v["forgotten"].as_str().unwrap_or("")),
        "move" => println!(
            "Moved {} from {} to {}: it is {} now (its old id still finds it).",
            v["was"].as_str().unwrap_or(""),
            v["from"].as_str().unwrap_or(""),
            v["agenda"].as_str().unwrap_or(""),
            v["task"].as_str().unwrap_or("")
        ),
        "requeue" => println!(
            "{} {} as #{} for {} ({}).",
            v["task"].as_str().unwrap_or(""),
            if v["sent"] == true { "sent again" } else { "queued again" },
            v["queue_id"],
            v["session"].as_str().unwrap_or(""),
            v["name"].as_str().unwrap_or("")
        ),
        _ => print_json(&v),
    }
    if let Some(left) = v["not_cancelled"].as_array() {
        for l in left {
            println!("Not cancelled: {}", l.as_str().unwrap_or(""));
        }
    }
    Ok(())
}

fn list_line(what: &str, v: &Value) {
    let items: Vec<String> = v.as_array().map(|a| a.iter().map(|x| x.as_str().map(String::from).unwrap_or_else(|| x.to_string())).collect()).unwrap_or_default();
    if !items.is_empty() {
        println!("{what}: {}.", items.join(", "));
    }
}

/// A new tab in `sp` running the session (Herdr's `tab.new`), and the window
/// left on the space it showed (`shown`). Returns the terminal's address.
fn start_in_space(sp: &spaces::Window, how: &accounts::Start, shown: Option<&spaces::Window>) -> Result<String> {
    let argv = serde_json::to_string(&accounts::command(how))?;
    let folder = how.cwd.map(String::from).unwrap_or_else(|| sp.folder.clone());
    let mut args = vec!["do", "tab.new", "--space", &sp.id, "--name", how.name, "--argv", &argv];
    if !folder.is_empty() {
        args.extend(["--folder", &folder]);
    }
    let out = match std::process::Command::new(config::herdr_app_bin()).args(&args).stdin(std::process::Stdio::null()).output() {
        Ok(o) => o,
        Err(e) => bail!("herdr-app: {e}"),
    };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let Some(terminal) = v["terminal"].as_str() else {
        bail!("herdr-app tab.new: {}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim());
    };
    let address = match &sp.machine {
        Some(m) if !terminal.contains('/') => format!("{m}/{terminal}"),
        _ => terminal.to_string(),
    };
    // A tab's terminal has no hc name: the tower's own label stands in (see `hc::name`).
    let label = format!("tower.name={}", how.name);
    let _ = hc::run(&["label", &address, &label]);
    // tab.new shows the new tab; give the window back to the space it showed.
    if let Some(was) = shown
        && was.id != sp.id
    {
        let _ = std::process::Command::new(config::herdr_app_bin()).args(["do", "space.select", "--id", &was.id]).output();
    }
    Ok(address)
}

/// A new space called `name`, its first tab the session (as `tab.new` would
/// make it in a space that exists): its address.
fn new_space_with(name: &str, how: &accounts::Start, shown: Option<&spaces::Window>) -> Result<String> {
    let argv = serde_json::to_string(&accounts::command(how))?;
    let folder = how.cwd.map(String::from).unwrap_or_default();
    let mut args = vec!["do", "space.new", "--name", name, "--tab", how.name, "--argv", &argv];
    if !folder.is_empty() {
        args.extend(["--folder", &folder]);
    }
    if let Some(m) = how.on {
        args.extend(["--machine", m]);
    }
    let out = match std::process::Command::new(config::herdr_app_bin()).args(&args).stdin(std::process::Stdio::null()).output() {
        Ok(o) => o,
        Err(e) => bail!("herdr-app: {e}"),
    };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let Some(terminal) = v["terminal"].as_str() else {
        bail!("herdr-app space.new: {}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim());
    };
    let address = match how.on {
        Some(m) if !terminal.contains('/') => format!("{m}/{terminal}"),
        _ => terminal.to_string(),
    };
    let label = format!("tower.name={}", how.name);
    let _ = hc::run(&["label", &address, &label]);
    // space.new shows the new space; give the window back to the one it showed.
    if let Some(was) = shown {
        let _ = std::process::Command::new(config::herdr_app_bin()).args(["do", "space.select", "--id", &was.id]).output();
    }
    Ok(address)
}

/// A new space called `name` that opens on its home tab (a shell in `home`,
/// beside the space's worktrees: see `worktrees::home_of`), the session a
/// tab after it: the session's address. Herdr's sidebar places a space by
/// its first terminal's folder and nests one in a worktree under the
/// space that holds the repo's own checkout; the home tab is in none.
fn new_space_at_home(name: &str, home: &str, how: &accounts::Start, shown: Option<&spaces::Window>) -> Result<String> {
    let args = ["do", "space.new", "--name", name, "--tab", name, "--folder", home];
    let out = match std::process::Command::new(config::herdr_app_bin()).args(args).stdin(std::process::Stdio::null()).output() {
        Ok(o) => o,
        Err(e) => bail!("herdr-app: {e}"),
    };
    let v: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    let Some(terminal) = v["terminal"].as_str() else {
        bail!("herdr-app space.new: {}{}", String::from_utf8_lossy(&out.stdout).trim(), String::from_utf8_lossy(&out.stderr).trim());
    };
    // The tower's own tab, never taken for a session.
    let _ = hc::run(&["label", terminal, worktrees::LABEL_HOME, &format!("tower.name={name}")]);
    let made = spaces::windows().into_iter().find(|w| w.name == name && w.machine.is_none());
    let address = match made {
        Some(sp) => start_in_space(&sp, how, shown),
        None => Err(anyhow::anyhow!("herdr-app made the space \"{name}\", but its window doesn't list it")),
    };
    // space.new shows the new space; give the window back to the one it showed.
    if let Some(was) = shown {
        let _ = std::process::Command::new(config::herdr_app_bin()).args(["do", "space.select", "--id", &was.id]).output();
    }
    address
}

/// The space a session landed in, once the voice has given it a tab (up to 3 s).
fn placed_space(address: &str) -> Option<String> {
    for _ in 0..12 {
        let t = hc::get(address)?;
        if let Some(sp) = t["labels"]["where"].as_str().and_then(|w| w.split(" / ").next()).filter(|s| !s.is_empty()) {
            return Some(sp.to_string());
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
    }
    None
}

/// `tower behavior ...`.
fn behavior_cmd(action: &str, arg: &[String], title: Option<String>, category: Option<String>, summary: Option<String>, text: Option<String>, json: bool) -> Result<()> {
    use behaviors::{Op, Patch, Store};
    let store = Store::open();
    let id = arg.first().cloned().unwrap_or_default();
    let need_id = || -> Result<String> {
        if id.is_empty() {
            bail!("tower behavior {action} <id> (ids: tower behavior list)");
        }
        Ok(id.clone())
    };
    let op = match action {
        "list" | "ls" => {
            if json || !std::io::stdout().is_terminal() {
                print_json(&behaviors::listing());
                return Ok(());
            }
            let mut last = String::new();
            for b in store.list() {
                if b.category != last {
                    println!("\n{}", b.category);
                    last = b.category.clone();
                }
                println!("  {} {:<34} {}", if b.enabled { "●" } else { "○" }, b.id, b.summary);
            }
            return Ok(());
        }
        "show" => {
            let Some(b) = store.get(&need_id()?) else { bail!("no behavior {id}") };
            if json || !std::io::stdout().is_terminal() {
                print_json(&serde_json::to_value(&b)?);
            } else {
                println!("{} ({}, {}, {})\n{}\n\n{}", b.title, b.category, b.source, if b.enabled { "on" } else { "off" }, b.summary, b.text.trim());
            }
            return Ok(());
        }
        "history" => {
            for c in store.history().iter().rev().take(20) {
                println!("{} {:<8} {:<30} by {}", c.at, c.op, c.title, c.by);
            }
            return Ok(());
        }
        "prompt" => {
            print!("{}", store.prompt());
            return Ok(());
        }
        "add" => {
            let body = text.unwrap_or_else(|| arg.join(" "));
            let Some(title) = title else { bail!("tower behavior add --title \"…\" [--category …] [--summary \"…\"] \"<the rule>\"") };
            Op::Add { title, category: category.unwrap_or_else(|| "Misc".into()), summary: summary.unwrap_or_default(), text: body }
        }
        "edit" => Op::Edit { id: need_id()?, patch: Patch { title, category, summary, text, enabled: None } },
        "enable" | "disable" => Op::Edit { id: need_id()?, patch: Patch { enabled: Some(action == "enable"), ..Default::default() } },
        "remove" | "rm" | "delete" => Op::Remove { id: need_id()? },
        "undo" => Op::Undo,
        other => bail!("tower behavior {other}: use list, show, add, edit, enable, disable, remove, undo, history"),
    };
    let by = behaviors::caller();
    let (b, c) = behaviors::apply(op, by)?;
    let view = c.view();
    let _ = protocol::send(&Request::BehaviorsChanged { by: by.into(), change: view.clone(), from: peers::caller() });
    if json || !std::io::stdout().is_terminal() {
        print_json(&json!({ "behavior": b, "change": view }));
    } else {
        println!("{} {} ({}).", c.op, c.title, c.id);
        let d = view["diff"].as_str().unwrap_or("");
        if !d.is_empty() {
            println!("{d}");
        }
    }
    Ok(())
}

/// `tower accounts`.
/// `tower accounts browser [<account> [<browser>]]`: each account's browser,
/// one's, or sets one's (through the mod: `accounts::set_browser`).
fn accounts_browser(words: &[String]) -> Result<()> {
    let list = accounts::list()?;
    if list.is_empty() {
        bail!("No Claude accounts: the claude-accounts mod (cca) isn't installed.");
    }
    let one = |w: &str| -> Result<String> {
        let w = w.trim();
        list.iter().find(|a| a.name.eq_ignore_ascii_case(w)).map(|a| a.name.clone()).map(Ok).unwrap_or_else(|| accounts::resolve(Some(w), &list).map(|a| a.unwrap_or_default()))
    };
    match words {
        [] => {
            for a in &list {
                println!("{:<12} {}", a.name, accounts::browser_word(a.browser.as_deref()));
            }
            let have = accounts::installed_browsers().iter().map(|b| accounts::browser_word(Some(b))).collect::<Vec<_>>().join(", ");
            println!("\nSet one: tower accounts browser <account> <{}{}system>", have.to_lowercase().replace(", ", "|"), if have.is_empty() { "" } else { "|" });
        }
        [name] => {
            let name = one(name)?;
            let a = list.iter().find(|a| a.name == name).ok_or_else(|| anyhow::anyhow!("no account {name:?}"))?;
            println!("{name}: links open in {}", accounts::browser_word(a.browser.as_deref()));
        }
        [name, browser @ ..] => {
            let name = one(name)?;
            let set = accounts::set_browser(&name, &browser.join(" "))?;
            let shown = accounts::browser_word((set != accounts::SYSTEM).then_some(set.as_str()));
            println!("{name}: links open in {shown} now: its sessions' (those started by cca, at once) and the ones the tower opens.");
        }
    }
    Ok(())
}

/// The account for a task's MCP needs (`--needs-mcp`, and the services its
/// words name: `mcps::needs_of`), as `mcps::choose` has it. None: it needs
/// none, or no accounts are known. On another machine its accounts' servers
/// aren't read: that is said, and the account stays.
/// (`cached`: what was read last; `fresh`: read again if it is old, only
/// when the task needs one; `out`: an account out of usage now.)
#[allow(clippy::too_many_arguments)]
fn mcp_route(
    want: &mcps::Want,
    asked: &[String],
    task: &str,
    on: Option<&str>,
    known: &[accounts::Account],
    cached: &mcps::Map,
    fresh: impl FnOnce() -> mcps::Map,
    out: &dyn Fn(&str) -> bool,
) -> Option<(mcps::Choice, Vec<String>)> {
    if known.is_empty() {
        return None;
    }
    let needs = mcps::needs_of(asked, task, cached);
    if needs.is_empty() {
        return None;
    }
    if let Some(m) = on {
        let account = want.asked.or(want.fallback).unwrap_or_default().to_string();
        let note = format!("the MCP servers it needs ({}) aren't checked on {m}: only this Mac's accounts' are read", needs.join(", "));
        return Some((mcps::Choice { account, moved: false, why: String::new(), notes: vec![note] }, needs));
    }
    let map = fresh();
    mcps::choose(&mcps::Want { needs: &needs, ..*want }, known, &map, out).map(|c| (c, needs))
}

/// Every account's MCP servers, for `tower accounts`: read now with
/// `--refresh`, else what was read last unless it is stale (`mcps::current`).
fn mcp_map(refresh: bool) -> mcps::Map {
    if refresh {
        return mcps::refresh().unwrap_or_else(|e| {
            eprintln!("tower: couldn't read the accounts' MCP servers now ({e:#}): what was read last");
            mcps::load()
        });
    }
    mcps::current()
}

fn list_accounts(on: Option<&str>, refresh: bool, json_out: bool) -> Result<()> {
    let list = match on {
        None => accounts::list()?,
        Some(m) => accounts::list_on(m),
    };
    // Only this Mac's accounts' servers are read.
    let map = if on.is_none() && !list.is_empty() { mcp_map(refresh) } else { mcps::Map::default() };
    let now = history::now_ms();
    if std::io::stdout().is_terminal() && !json_out {
        if list.is_empty() {
            println!(
                "No Claude accounts: the claude-accounts mod (cca) isn't installed{}.",
                on.map(|m| format!(" on {m}")).unwrap_or_default()
            );
        }
        for (i, a) in list.iter().enumerate() {
            println!("{} {:<12} {:<28} links in {}", if i == 0 { "*" } else { " " }, a.name, a.email, accounts::browser_word(a.browser.as_deref()));
            match map.of(&a.name) {
                Some(o) => println!("    MCP: {}  ({})", mcps::line(o), mcps::checked_words(o, now)),
                None if on.is_none() => println!("    MCP: not read yet (tower accounts --refresh)"),
                None => {}
            }
        }
        if on.is_some() && !list.is_empty() {
            println!("(MCP servers are only read for this Mac's accounts.)");
        }
    } else {
        let accounts: Vec<Value> = list
            .iter()
            .map(|a| {
                let mut v = json!(a);
                if let Some(o) = map.of(&a.name) {
                    let sum = mcps::summary(o);
                    v["mcp"] = json!({
                        "connected": sum.usable, "needs_sign_in": sum.needs_sign_in, "failing": sum.failing,
                        "servers": o.servers, "dir": o.dir, "checked_ms": o.checked_ms, "read_ms": o.read_ms, "error": o.error,
                    });
                }
                v
            })
            .collect();
        print_json(&json!({ "default": list.first().map(|a| &a.name), "accounts": accounts, "mcp_read_ms": (map.at_ms > 0).then_some(map.at_ms) }));
    }
    Ok(())
}

/// `tower accounts mcp [<account>]`: every account's MCP servers, one a
/// line, with where each comes from and what it reaches.
fn accounts_mcp(only: Option<&str>, refresh: bool, json_out: bool) -> Result<()> {
    let list = accounts::list()?;
    if list.is_empty() {
        bail!("no Claude accounts: the claude-accounts mod (cca) isn't installed");
    }
    let only = match only {
        Some(w) => Some(accounts::resolve(Some(w), &list)?.unwrap_or_default()),
        None => None,
    };
    let map = mcp_map(refresh);
    let shown: Vec<&mcps::Of> = list.iter().filter(|a| only.as_ref().is_none_or(|o| *o == a.name)).filter_map(|a| map.of(&a.name)).collect();
    if json_out || !std::io::stdout().is_terminal() {
        print_json(&json!({ "read_ms": (map.at_ms > 0).then_some(map.at_ms), "accounts": shown }));
        return Ok(());
    }
    if shown.is_empty() {
        println!("The accounts' MCP servers aren't read yet: tower accounts mcp --refresh.");
    }
    let now = history::now_ms();
    for o in shown {
        println!("{}  ({}{})", o.account, mcps::checked_words(o, now), if o.dir.is_empty() { String::new() } else { format!("; profile {}", o.dir) });
        if o.servers.is_empty() {
            println!("  no MCP servers");
        }
        for s in &o.servers {
            let place = s.project.as_deref().map(|p| format!(" in {p} only")).unwrap_or_default();
            println!("  {:<14} {:<9} {:<26} {}{place}", s.label, s.source.word(), s.status.word(), s.target);
        }
        println!();
    }
    Ok(())
}

/// `tower accounts --usage`: the board (`usage::board`, read now from cca
/// and the failover's book, as the daemon reads it) and every seat in the
/// state, with its account.
fn accounts_usage(json_out: bool) -> Result<()> {
    let now = history::now_ms();
    let (list, used) = accounts::list_with_usage()?;
    let mut state: Value = std::fs::read_to_string(config::ui_dir().join("state.json")).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    // Who is moving only the daemon knows: as its board says.
    let moving = usage::of_state(&state).map(|b| b.moving).unwrap_or_default();
    let board = usage::board(&list, &used, &failover::load_from(&failover::path()), &moving, now);
    // A daemon that doesn't say a tower's account: asked of its terminal here.
    for b in state["brains"].as_array_mut().into_iter().flatten() {
        if b["account"].as_str().is_none_or(str::is_empty)
            && let Some(a) = b["address"].as_str().and_then(accounts::of_address)
        {
            b["account"] = json!(a);
        }
    }
    let groups = usage::seats(&state, Some(&board));
    if json_out || !std::io::stdout().is_terminal() {
        print_json(&json!({ "accounts": board, "groups": groups }));
        return Ok(());
    }
    if board.list.is_empty() {
        println!("No Claude accounts: the claude-accounts mod (cca) isn't installed.");
    }
    for l in &board.list {
        let mut tags = vec![];
        if l.default {
            tags.push("the default".to_string());
        }
        if board.starts_on.as_deref() == Some(l.name.as_str()) {
            tags.push("new sessions start here".to_string());
        }
        let tags = if tags.is_empty() { String::new() } else { format!("  ({})", tags.join(", ")) };
        println!("{}  {}{tags}", l.name, l.email);
        // The 5-hour window only for an account that has one (`Line::rows`).
        let windows: Vec<String> = l.rows().into_iter().map(|(label, w)| usage::window_words(if label == "5-hour" { "5h" } else { "7d" }, w, now)).collect();
        println!("  {}", windows.join("   "));
        let out = usage::out_words(l, now);
        if !out.is_empty() {
            println!("  {out}");
        }
        let (sessions, towers) = usage::on(&groups, &l.name);
        println!("  runs {sessions} session(s) and {towers} tower(s)");
    }
    for g in &groups {
        println!("\n{}", g.title());
        for s in &g.seats {
            let mut line = format!("  {} ({}){}  {}", s.name, s.address, if s.tower { " tower" } else { "" }, s.account.as_deref().unwrap_or("–"));
            if let Some(m) = &s.moved {
                line.push_str(&format!("  · {}", usage::moved_words(m, now)));
            }
            if s.moving {
                line.push_str("  · moving now");
            }
            if s.waiting {
                line.push_str("  · waits for an account");
            }
            println!("{line}");
        }
    }
    Ok(())
}

/// A session on screen for the user: Herdr goes to its space and tab
/// (`show_terminal`) and then comes in front of whatever app they're in.
/// This is what "Show in Herdr", `tower show` and the phone's show mean.
/// (The radar's showing of a session a brain started is `show_terminal`
/// alone: Herdr isn't pulled over the user's work unasked.)
pub fn show_in_front(address: &str) -> Result<()> {
    show_terminal(address)?;
    let argv = herdr_front_argv(&config::herdr_app_bin(), std::env::var_os("PATH").as_deref());
    let mut cmd = std::process::Command::new(&argv[0]);
    cmd.args(&argv[1..]);
    match hc::output_within(cmd, "bringing Herdr forward", std::time::Duration::from_secs(10)) {
        Ok(o) if o.code == 0 => Ok(()),
        Ok(o) => bail!("it's on its tab, but Herdr didn't come forward: {}", o.stderr.trim()),
        Err(e) => bail!("it's on its tab, but Herdr didn't come forward: {e:#}"),
    }
}

/// What brings Herdr in front. On macOS, `open` on the app bundle that
/// `herdr-app` lives in: `~/.local/bin/herdr-app` is a link to
/// `Herdr.app/Contents/MacOS/Herdr`, and opening that bundle brings the
/// running Herdr forward as it is. A `herdr-app` outside a bundle (a
/// stand-in, or not on macOS) runs bare, which is Herdr's own way to open
/// or raise its window.
fn herdr_front_argv(bin: &std::path::Path, path: Option<&std::ffi::OsStr>) -> Vec<std::ffi::OsString> {
    // A bare name is found as the shell would find it.
    let found = if bin.components().count() > 1 { Some(bin.to_path_buf()) } else { path.and_then(|p| std::env::split_paths(p).map(|d| d.join(bin)).find(|f| f.is_file())) };
    let bundle = found.and_then(|f| std::fs::canonicalize(f).ok()).and_then(|real| real.ancestors().find(|a| a.extension().is_some_and(|e| e == "app")).map(std::path::Path::to_path_buf));
    match bundle {
        Some(app) if cfg!(target_os = "macos") => vec!["open".into(), app.into_os_string()],
        _ => vec![bin.as_os_str().to_os_string()],
    }
}

pub fn show_terminal(address: &str) -> Result<()> {
    let Some(t) = hc::get(address) else { bail!("no terminal {address}") };
    let addr = t["address"].as_str().unwrap_or(address).to_string();
    let shown = t["labels"].get("herdr.space").is_some();
    let args: Vec<&str> = if shown {
        vec!["do", "agent.focus", "--terminal", &addr]
    } else {
        vec!["do", "terminal.keep", "--terminal", &addr, "--place", "tab"]
    };
    let out = std::process::Command::new(config::herdr_app_bin()).args(&args).output();
    match out {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => bail!("herdr-app: {}{}", String::from_utf8_lossy(&o.stdout).trim(), String::from_utf8_lossy(&o.stderr).trim()),
        Err(e) => bail!("herdr-app: {e}"),
    }
}

/// A command line, parsed as `tower` parses it, on a thread with the stack
/// the program's own main thread has: clap builds every command first, and
/// in a debug build that takes more than a test thread's 2 MiB.
#[cfg(test)]
pub(crate) fn parse_args(args: &[&str]) -> Result<Cmd, clap::Error> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    std::thread::Builder::new().stack_size(8 << 20).spawn(move || Cli::try_parse_from(args).map(|c| c.cmd)).expect("a thread").join().expect("parsed")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The user said to wait until they say go; later a session says "wait, not today".
    #[test]
    fn r47b_a_later_wait_doesnt_end_the_users_open_one() {
        let f = std::env::temp_dir().join(format!("r47b-deploys-{}.json", std::process::id()));
        let day = 24 * 60 * 60_000;
        deploys_cmd("wait", "until I say go", Some("shop"), &f, 1_000).unwrap();
        deploys_cmd("wait", "not today", Some("shop"), &f, 2_000).unwrap();
        let on = |now| deploys::Holds::load(&f).over(Some("shop"), &[], now).is_some();
        assert!(on(3_000));
        assert!(on(2_000 + 2 * day), "gone after a day, and nobody said go");
    }

    /// "Show in Herdr" brought Herdr nowhere: the window switched to the
    /// session behind the app in front. What brings it forward is the app
    /// bundle `herdr-app` links into, opened; a stand-in runs bare.
    #[test]
    #[cfg(target_os = "macos")]
    fn showing_a_session_brings_the_herdr_app_that_herdr_app_links_to_forward() {
        use std::ffi::OsString;
        let dir = std::env::temp_dir().join(format!("tower-herdr-front-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let exe = dir.join("Apps/Herdr.app/Contents/MacOS/Herdr");
        std::fs::create_dir_all(exe.parent().unwrap()).unwrap();
        std::fs::write(&exe, "").unwrap();
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::os::unix::fs::symlink(&exe, dir.join("bin/herdr-app")).unwrap();
        let stand_in = dir.join("fake-herdr-app");
        std::fs::write(&stand_in, "").unwrap();
        let path = std::env::join_paths([dir.join("empty"), dir.join("bin")]).unwrap();
        let bundle = std::fs::canonicalize(dir.join("Apps/Herdr.app")).unwrap();
        let open = vec![OsString::from("open"), bundle.into_os_string()];
        // The installed way: a bare `herdr-app`, found on PATH, a link into the bundle.
        assert_eq!(herdr_front_argv(std::path::Path::new("herdr-app"), Some(&path)), open);
        // The same link, named by its path.
        assert_eq!(herdr_front_argv(&dir.join("bin/herdr-app"), None), open);
        // A stand-in (`HERDER_TOWER_HERDR_APP`) outside any bundle: it runs bare, so no real Herdr is touched.
        assert_eq!(herdr_front_argv(&stand_in, Some(&path)), vec![stand_in.clone().into_os_string()]);
        // Not on PATH at all: bare too (Herdr's own "opens or raises the window", or the error it gives).
        assert_eq!(herdr_front_argv(std::path::Path::new("herdr-app"), Some(&std::env::join_paths([dir.join("empty")]).unwrap())), vec![OsString::from("herdr-app")]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_sessions_model_is_kept_beside_the_rest_of_the_config() {
        let old = "brain = \"claude\"\n\n[brains]\nmodel = \"claude-fable-5-2\"\n\n[sessions]\n# asked of this one\nadvisor = \"opus\"\n";
        let new = with_session_model(old, Some("opus 5.6"), Some("Max")).unwrap();
        let c = config::Config::from_text(&new).unwrap();
        assert_eq!((c.sessions.model.as_str(), c.sessions.effort.as_str(), c.sessions.advisor.as_str()), ("claude-opus-5-6", "max", "opus"));
        assert_eq!((c.brains.model.as_str(), c.brains.effort.as_str()), ("claude-fable-5-2", "high"), "the towers' own is left alone");
        assert!(new.contains("# asked of this one"));
        // One without the other, the account's own, none (nothing changes), and what is no effort.
        let one = config::Config::from_text(&with_session_model(&new, None, Some("low")).unwrap()).unwrap().sessions;
        assert_eq!((one.model.as_str(), one.effort.as_str()), ("claude-opus-5-6", "low"));
        assert_eq!(config::Config::from_text(&with_session_model(&new, Some("default"), None).unwrap()).unwrap().sessions.runs_on(), (None, Some("max".into())));
        assert_eq!(with_session_model(old, None, None).unwrap(), old);
        assert!(with_session_model(old, None, Some("huge")).is_err());
        assert!(config::Config::from_text(&with_session_model("", Some("sonnet"), None).unwrap()).unwrap().sessions.runs_on().0.as_deref() == Some("sonnet"), "a file with no [sessions] yet");
    }

    #[test]
    fn tower_start_takes_the_account_that_has_the_mcp_its_task_needs() {
        let known: Vec<accounts::Account> = ["default", "orca"].iter().map(|n| accounts::Account { name: n.to_string(), email: String::new(), browser: None }).collect();
        let map = mcps::sample();
        let none_out = |_: &str| false;
        let route = |asked: Option<&str>, flag: &[&str], task: &str, on: Option<&str>| {
            let flag: Vec<String> = flag.iter().map(|f| f.to_string()).collect();
            let want = mcps::Want { needs: &[], asked, fallback: Some(asked.unwrap_or("default")), folder: None };
            mcp_route(&want, &flag, task, on, &known, &map, || map.clone(), &none_out)
        };
        // Nothing named: nothing read, nothing said.
        assert!(route(None, &[], "fix the login bug", None).is_none());
        // Its words name Sentry: orca, and why.
        let (c, needs) = route(None, &[], "look at the Sentry crash", None).unwrap();
        assert_eq!((c.account.as_str(), c.moved, needs), ("orca", true, vec!["Sentry".to_string()]));
        // --needs-mcp youtrack: nobody has it, said plainly; it stays on the default.
        let (c, _) = route(None, &["youtrack"], "tidy up", None).unwrap();
        assert_eq!((c.account.as_str(), c.moved), ("default", false));
        assert_eq!(c.notes, ["no account has YouTrack (neither default nor orca), so it runs on default without it"]);
        // --account default wins; what it lacks is said.
        let (c, _) = route(Some("default"), &["sentry"], "x", None).unwrap();
        assert_eq!((c.account.as_str(), c.moved, c.notes.len()), ("default", false, 1));
        // On another machine: not read there, and said so.
        let (c, _) = route(None, &["sentry"], "x", Some("vps")).unwrap();
        assert_eq!((c.account.as_str(), c.moved), ("default", false));
        assert!(c.notes[0].contains("aren't checked on vps"), "{:?}", c.notes);
        // No accounts (no mod): nothing.
        let want = mcps::Want { needs: &[], asked: None, fallback: None, folder: None };
        assert!(mcp_route(&want, &["sentry".into()], "x", None, &[], &map, || map.clone(), &none_out).is_none());
    }

    #[test]
    fn a_launch_says_whether_its_prs_get_a_reviewer() {
        let flags = |args: &[&str]| match parse_args(&[&["tower", "launch", "Fix the login"], args].concat()) {
            Ok(Cmd::Launch { review, no_review, .. }) => Ok((review, no_review)),
            Ok(_) => Err("another command".to_string()),
            Err(e) => Err(e.kind().to_string()),
        };
        assert_eq!(flags(&[]), Ok((false, false)), "neither: as the space has it (on)");
        assert_eq!(flags(&["--review"]), Ok((true, false)));
        assert_eq!(flags(&["--no-review"]), Ok((false, true)));
        assert!(flags(&["--review", "--no-review"]).is_err(), "one or the other");
        assert!(flags(&["--draft", "--no-review"]).is_err(), "a draft opens nothing to review");
        // The space's own switch, and the reviews' commands.
        assert!(matches!(parse_args(&["tower", "space", "review", "fix-login", "off"]), Ok(Cmd::Space { ref what, .. }) if what == "review"));
        let report = parse_args(&["tower", "review", "report", "acme/shop#12", "--critical", "2", "a crash", "on empty carts"]);
        assert!(matches!(report, Ok(Cmd::Review { ref action, ref pr, critical: Some(2), ref text, .. }) if action.as_deref() == Some("report") && pr.as_deref() == Some("acme/shop#12") && text.join(" ") == "a crash on empty carts"));
    }
}
