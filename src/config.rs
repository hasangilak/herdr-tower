//! Where the tower keeps things, and the settings in `~/.config/herder-tower/config.toml`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

pub fn home() -> PathBuf {
    dirs::home_dir().expect("no home directory")
}

/// `~/.config/herder-tower`: config.toml and the brain's folder.
pub fn config_dir() -> PathBuf {
    std::env::var_os("HERDER_TOWER_HOME").map(PathBuf::from).unwrap_or_else(|| tests_own("config").unwrap_or_else(|| home().join(".config/herder-tower")))
}

/// The folder the tower's agent (the brain) runs in: its CLAUDE.md, AGENTS.md and hooks.
pub fn brain_dir() -> PathBuf {
    config_dir().join("brain")
}

/// Where each space's own brain has its folder (`brains/<space-slug>/`, see `crate::brains`).
pub fn brains_dir() -> PathBuf {
    config_dir().join("brains")
}

/// `~/.local/state/herder-tower`: the daemon's socket.
pub fn state_dir() -> PathBuf {
    std::env::var_os("HERDER_TOWER_STATE").map(PathBuf::from).unwrap_or_else(|| tests_own("state").unwrap_or_else(|| home().join(".local/state/herder-tower")))
}

/// Under test, a folder of the test run's own: no test reads or writes the
/// user's files, and none reaches the running tower's socket. It begins
/// empty: an earlier run may have had the same process id.
pub fn tests_own(name: &str) -> Option<PathBuf> {
    static EMPTIED: std::sync::Once = std::sync::Once::new();
    cfg!(test).then(|| {
        let dir = std::env::temp_dir().join(format!("herder-tower-test-{}", std::process::id()));
        EMPTIED.call_once(|| drop(std::fs::remove_dir_all(&dir)));
        dir.join(name)
    })
}

/// The folder the Herdr mod watches. Only `state.json` lives here, so the
/// mod wakes for nothing else.
pub fn ui_dir() -> PathBuf {
    state_dir().join("ui")
}

pub fn socket_path() -> PathBuf {
    state_dir().join("tower.sock")
}

/// `~/.local/share/herder-tower`: Whisper models, the history, attached files.
pub fn data_dir() -> PathBuf {
    std::env::var_os("HERDER_TOWER_DATA").map(PathBuf::from).unwrap_or_else(|| tests_own("data").unwrap_or_else(|| home().join(".local/share/herder-tower")))
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// Under test, where a program of the user's isn't: a click on a drawn panel
/// runs `tower ask`, `tower answer` and more, and the installed `tower` hands
/// them to the running one, whatever folders the test has. A test that means
/// to start one brings a stand-in.
pub fn tests_none(name: &str) -> Option<PathBuf> {
    cfg!(test).then(|| PathBuf::from("/nonexistent").join(name))
}

/// The `hc` binary: on PATH, else where Herdr installs it.
pub fn hc_bin() -> PathBuf {
    if let Some(p) = std::env::var_os("HERDER_TOWER_HC") {
        return PathBuf::from(p);
    }
    if let Some(none) = tests_none("hc") {
        return none;
    }
    for dir in std::env::var("PATH").unwrap_or_default().split(':') {
        for name in ["hc", "herdr-core"] {
            let p = PathBuf::from(dir).join(name);
            if p.is_file() {
                return p;
            }
        }
    }
    home().join(".local/bin/herdr-core")
}

/// The `herdr-app` program (Herdr's window: its spaces and tabs): on PATH,
/// or `HERDER_TOWER_HERDR_APP` (a stand-in, for trying things out).
pub fn herdr_app_bin() -> PathBuf {
    std::env::var_os("HERDER_TOWER_HERDR_APP").filter(|p| !p.is_empty()).map(PathBuf::from).or_else(|| tests_none("herdr-app")).unwrap_or_else(|| PathBuf::from("herdr-app"))
}

/// This program, as installed (a stable path for hooks and the mod).
pub fn tower_bin() -> PathBuf {
    let installed = home().join(".local/bin/tower");
    let given = std::env::var_os("HERDER_TOWER_BIN").map(PathBuf::from);
    if let Some(none) = tests_none("tower") {
        return given.filter(|p| !same_program(p, &installed)).unwrap_or(none);
    }
    if let Some(p) = given {
        return p;
    }
    if installed.exists() {
        return installed;
    }
    std::env::current_exe().unwrap_or(installed)
}

/// `a` is `b`, also by a link or another way to it.
fn same_program(a: &Path, b: &Path) -> bool {
    a == b || a.canonicalize().is_ok_and(|a| b.canonicalize().is_ok_and(|b| a == b))
}

/// This program itself, to start again. Under test that is the test run, and
/// it isn't started from inside one.
pub fn this_program() -> std::io::Result<PathBuf> {
    if cfg!(test) { Ok(tower_bin()) } else { std::env::current_exe() }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Kokoro voice, or a blend such as `af_bella(2)+af_sky(1)`.
    pub voice: String,
    /// Kokoro speed, 0.5 to 2.0.
    pub speed: f32,
    /// A whisper.cpp GGML model file.
    pub whisper_model: PathBuf,
    /// Language spoken to the tower (`en`, `de`, ... or `auto`).
    pub language: String,
    /// How the microphone starts: `ptt` (press to talk), `handsfree` (always
    /// listening for a wake word) or `off`.
    pub mode: String,
    /// In hands-free mode, an utterance is for the tower only when it starts
    /// with one of these.
    pub wake_words: Vec<String>,
    /// Words that stop the tower talking.
    pub stop_words: Vec<String>,
    /// The key that talks to the tower, anywhere on the Mac: `ctrl` (either
    /// Control), `left_ctrl`, `right_ctrl` or `off`. Tap it to start a take
    /// that ends on a pause; hold it to talk until you let go.
    pub talk_key: String,
    /// The microphone, by name; empty for the system default.
    pub input_device: String,
    /// Which agent is the brain: `claude` or `codex`.
    pub brain: String,
    /// The brain's model before `[brains] model` (`tower model`) chose it:
    /// still read from a file that has it and no `[brains] model`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_model: Option<String>,
    /// Its effort, likewise (`[brains] effort` now).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claude_effort: Option<String>,
    /// Extra arguments for `claude` when it is the brain.
    pub claude_args: Vec<String>,
    /// The brain's model when it is Codex (`gpt-6.1-terra`, ...; empty:
    /// Codex's own default from `~/.codex/config.toml`).
    pub codex_model: String,
    /// Its reasoning effort: `low`, `medium`, `high`, `xhigh`, ... (empty:
    /// Codex's own default).
    pub codex_effort: String,
    /// Its service tier: `priority` is Codex's fast mode, `default` the
    /// standard speed (empty: Codex's own default).
    pub codex_service_tier: String,
    /// Extra arguments for `codex` when it is the brain.
    pub codex_args: Vec<String>,
    pub vad: Vad,
    pub alerts: Alerts,
    /// The phone API (`tower phone`): off unless enabled.
    pub lan: Lan,
    /// The agent sessions themselves (`[sessions]`).
    pub sessions: Sessions,
    /// Risk and confidence: the confidence the tower needs to answer a
    /// question for the user, by risk (`[scoring]`, `crate::scoring`).
    pub scoring: crate::scoring::Thresholds,
    /// How session questions are handled (`tower policy`): `normal` (the
    /// tower answers routine ones itself, the user decides the rest),
    /// `keep-moving` (it answers more), `ask-everything`.
    pub question_policy: String,
    /// How many characters of a reply are read aloud at most.
    pub max_spoken_chars: usize,
    /// Said the moment a request reaches the brain, in turn ("Got it.").
    /// Empty: say nothing.
    pub ack: Vec<String>,
    /// Wait this long before the acknowledgement, and skip it if the brain
    /// has spoken by then (0: at once).
    pub ack_delay_ms: u64,
    /// Speak what the brain writes as it writes it (Claude Code), not only
    /// its final message when its turn is over.
    pub narrate: bool,
    /// Speech volume, 0 to 1.
    pub volume: f32,
    /// Play everything the tower says on this Mac, even while a phone is
    /// the voice or a phone asked (`tower mac-voice`; off: the phones
    /// play it, as they route it).
    pub voice_on_mac: bool,
    /// A soft bell before an alert (an agent needs you, a watch reports
    /// back), so you know it isn't the answer to what you asked.
    pub alert_cue: bool,
    /// Alerts wait this long for the answer to your request to be said.
    pub alert_wait_ms: u64,
    /// An alert that waited longer than this (seconds) is dropped unsaid.
    pub alert_max_age_secs: u64,
    /// How much the tower tells the user (`[tell]`, `tower tell`).
    pub tell: Tell,
    /// Spaces as missions (`[spaces]`): worktrees, dev ports, closing by itself.
    pub spaces: Spaces,
    /// The agenda ledger (`[agenda]`).
    pub agenda: Agenda,
    /// The send queue (`[queue]`).
    pub queue: Queue,
    /// The tower's brains (`[brains]`): one per open space, and the model they run on.
    pub brains: Brains,
    /// The PRs sessions open (`[prs]`): whether the tower merges low-risk ones into dev itself.
    pub prs: PrsCfg,
    /// The tower drives each space with a goal until it is met (`[drive]`, `tower drive`, `crate::drive`): off until the file says `enabled = true`.
    pub drive: crate::drive::Settings,
    /// YouTrack tickets for the PRs sessions open (`[youtrack]`, `tower youtrack`): off unless turned on.
    pub youtrack: YoutrackCfg,
    /// The spaces bugs found off a goal are spun out to (`[findings]`): how
    /// many work at once, the rest waiting in line (`crate::findings`).
    pub findings: FindingsCfg,
    /// The watch on the disk's free space (`[disk]`, `crate::disk`).
    pub disk: DiskCfg,
    /// The Claude Code watch (`[claude_code]`, `tower claude-code`): what
    /// of an update may touch the tower, on a card.
    pub claude_code: ClaudeCodeCfg,
    /// What `tower launch` opens (`[[setups]]`, `tower setups`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub setups: Vec<Setup>,
}

/// `[prs]` in config.toml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PrsCfg {
    /// The tower merges a PR into dev itself once its reviewer agreed and
    /// its CI checks pass (`crate::prscore::auto_path`, `tower automerge`),
    /// but what stays the user's (`crate::into_dev`): a database migration,
    /// secrets, money, deleting data, a real infrastructure or deploy
    /// change, a real auth or security change, a confirmed break, a hold
    /// they set, and a check that failed or could have run and didn't. It
    /// merges only once the user said so (`reach`); off: every PR is the
    /// user's to merge. Every merge into main or prod is the user's either way.
    pub auto_merge: bool,
    /// Its name until December 2026: what it says counts while the new one
    /// isn't set, so an off set then stays off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_merge_low_risk: Option<bool>,
    /// config.toml sets `auto_merge` itself (`from_text`).
    #[serde(skip)]
    pub auto_merge_said: bool,
    /// config.toml can't be read just now, or is suddenly empty or gone:
    /// these are the settings it had last, and nothing is merged on them.
    #[serde(skip)]
    pub unread: bool,
    /// Where a PR's dependents are looked for (`crate::impact`): every git
    /// checkout under these folders (`~` allowed).
    pub impact_roots: Vec<String>,
}

impl Default for PrsCfg {
    fn default() -> Self {
        Self { auto_merge: true, auto_merge_low_risk: None, auto_merge_said: false, unread: false, impact_roots: vec!["~/Work".into()] }
    }
}

impl PrsCfg {
    /// Whether auto-merge is on without the user having set it since it
    /// covers more than low-risk PRs: Some(true) on the word of the older
    /// `auto_merge_low_risk = true`, Some(false) by default. None: they set
    /// `[prs] auto_merge`, or an old off stands.
    pub fn auto_merge_unsaid(&self) -> Option<bool> {
        (self.auto_merge && !self.auto_merge_said).then_some(self.auto_merge_low_risk == Some(true))
    }

    /// How far auto-merge goes: held back while the user hasn't answered the
    /// card on what it covers now (both its answers set `auto_merge`).
    /// `nobody`: there was no one to ask (`daemon::automerge::say_wider`).
    ///
    /// Only an "on" that is in the file switches it on (a fresh install's
    /// file has none): a file that says nothing may be one that is being
    /// written, and the user's "off" may be what is missing.
    pub fn reach(&self, nobody: bool) -> crate::prscore::Reach {
        match self.auto_merge_unsaid() {
            Some(low_risk) if !nobody => crate::prscore::Reach::Asked { low_risk: low_risk && !self.unread },
            Some(_) => crate::prscore::Reach::Off,
            None => crate::prscore::Reach::of(self.auto_merge && !self.unread, false),
        }
    }
}

/// What the config.toml at `path` says now; nothing when there is none. Err:
/// it can't be read, so what it says isn't known, and nothing is written over it.
pub fn read_text(path: &std::path::Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        t => t.with_context(|| format!("reading {}", path.display())),
    }
}

/// Writes the config.toml at `path`: in one step (`crate::save::whole`), so
/// that whoever reads it meanwhile (the daemon looks every few seconds, another
/// command changes a key of its own) finds the old one or the new one, never an
/// empty or half a file.
pub fn write_text(path: &std::path::Path, text: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    crate::save::whole(path, text).with_context(|| format!("writing {}", path.display()))
}

/// Sets `[prs] auto_merge` in the config.toml at `path`. Whether what is in force changed.
pub fn set_auto_merge(path: &std::path::Path, on: bool) -> Result<bool> {
    let text = read_text(path)?;
    let was = Config::from_text(&text)?.prs.auto_merge;
    let new = with_table_key(&text, "prs", "auto_merge", if on { "true" } else { "false" });
    // Kept only once it reads back as asked.
    if Config::from_text(&new)?.prs.auto_merge != on {
        anyhow::bail!("couldn't set [prs] auto_merge in {}", path.display());
    }
    write_text(path, &new)?;
    Ok(was != on)
}

/// `[youtrack]` in config.toml: a YouTrack ticket for each PR a session
/// opens in a repo of these GitHub owners (`crate::youtrack`). The token is
/// never here: it is in the macOS Keychain (`tower youtrack token`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct YoutrackCfg {
    /// Tickets are made (off: none, and nothing is asked of YouTrack).
    pub enabled: bool,
    /// The YouTrack instance (`https://acme.youtrack.cloud`).
    pub url: String,
    /// The project tickets go into, by its short name (`EYF`) or its name,
    /// when `repo_projects` names none for the PR's repo.
    pub project: String,
    /// The project of each repo's tickets, by the repo's name (`sooner-app-web
    /// = "SOO"`) or `owner/name` (`[youtrack.repo_projects]`).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub repo_projects: std::collections::BTreeMap<String, String>,
    /// Their type (`Task`); empty: the project's default.
    pub issue_type: String,
    /// The GitHub owners whose repos' PRs get a ticket.
    pub github_owners: Vec<String>,
    /// The PR gets a comment with its ticket's link (the link back).
    pub link_pr: bool,
}

impl Default for YoutrackCfg {
    fn default() -> Self {
        Self { enabled: false, url: String::new(), project: String::new(), repo_projects: Default::default(), issue_type: String::new(), github_owners: vec!["eyzhub".into()], link_pr: true }
    }
}

/// `[brains]` in config.toml: one setting for every tower brain, the main
/// one and each space's own (see `crate::brains`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Brains {
    /// Each open space with a live session has a tower of its own
    /// (`tower-<space>`). Off: one brain for everything.
    pub per_space: bool,
    /// The model a brain is started on when it is Claude Code (`tower
    /// model`): a full name or one of the program's own aliases.
    pub model: String,
    /// Its effort: `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: String,
    /// The model comes from the older `claude_model` key (the file has no `[brains] model`).
    #[serde(skip)]
    pub model_from_old_key: bool,
    /// The effort comes from the older `claude_effort` key.
    #[serde(skip)]
    pub effort_from_old_key: bool,
}

impl Default for Brains {
    fn default() -> Self {
        Self {
            per_space: true,
            model: crate::brains::DEFAULT_MODEL.into(),
            effort: crate::brains::DEFAULT_EFFORT.into(),
            model_from_old_key: false,
            effort_from_old_key: false,
        }
    }
}

/// `[findings]` in config.toml: how many spaces a bug found off its goal
/// is spun out to at once (`crate::findings`). A finding published while
/// they are full waits in line, with no space and no tower of its own, and
/// its space opens when one of them closes, goes quiet or ready, or is
/// archived (`tower finding cap`, the panel's Settings).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct FindingsCfg {
    /// At most this many bug spaces at once, those opening counted. A bug
    /// space holds its place while it is at work (open: not quiet, ready,
    /// closed or archived) or any of its Claude processes still runs (a
    /// ready space whose session lives, woken by a note, holds it too).
    /// 0: no cap.
    pub max_open_spaces: u64,
    /// At most this many Claude processes for bug work: the bug spaces'
    /// sessions, their reviewers and their own towers. Each bug space counts
    /// as at least 3 (its session, its tower, its reviewer to come); a new
    /// one opens only with room for its 3, and a reviewer or a space's tower
    /// past its space's 3 waits for room. 0: no such cap. (12: four bug
    /// spaces of about 1.1 GB each, their reviewers' 0.5 GB more.)
    pub max_bug_sessions: u64,
    /// And a bug space opens only while fewer Claude Code and Codex sessions
    /// than this are live on this Mac, the towers' own included. 0: no such cap.
    pub max_open_sessions: u64,
    /// No bug work starts (no space, session, reviewer or tower) while macOS
    /// reports memory pressure at this level or worse: "warning" (the
    /// default), "critical", or "off".
    pub memory: String,
    /// Nor while less than this share of the RAM is free (macOS's "memory
    /// free percentage"). 0: no such floor.
    pub min_free_percent: u64,
    /// Nor while this many GB of swap or more are in use and under twice
    /// `min_free_percent` is free (macOS keeps pages in swap long after the
    /// pressure is gone: swap alone doesn't hold). 0: no such cap.
    pub max_swap_gb: u64,
    /// While memory stays tight this many seconds, the own towers of bug
    /// spaces whose sessions are all idle stop (and start again once it
    /// eases). 0: never.
    pub stop_idle_towers_after_s: u64,
    /// A finding's bug space is closed by the tower once every PR of it is
    /// merged into dev and nothing there works or waits on the user: its
    /// sessions, reviewer and own tower end, its clean worktrees go (as
    /// `tower space close`, never forced). See `crate::merged`.
    pub close_when_merged: bool,
}

impl Default for FindingsCfg {
    fn default() -> Self {
        Self {
            max_open_spaces: 4,
            max_bug_sessions: 12,
            max_open_sessions: 0,
            memory: "warning".into(),
            min_free_percent: 15,
            max_swap_gb: 8,
            stop_idle_towers_after_s: 120,
            close_when_merged: true,
        }
    }
}

/// `[disk]` in config.toml: the GB left on the disk the tower's state lies on
/// from which something follows (`crate::disk`). 0: never.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiskCfg {
    /// Each space's tower gets one note with the biggest build and temporary
    /// folders of its sessions.
    pub note_under_gb: u64,
    /// No session, reviewer or bug space opens by itself.
    pub hold_under_gb: u64,
    /// The user gets one card.
    pub card_under_gb: u64,
}

impl Default for DiskCfg {
    fn default() -> Self {
        Self { note_under_gb: 20, hold_under_gb: 10, card_under_gb: 5 }
    }
}

/// `[claude_code]` in config.toml: when Claude Code updates, the tower
/// reads what changed (its changelog, and the text new in its binary) for
/// what touches what it reads, and says so on a card (`crate::claude_code`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClaudeCodeCfg {
    /// Look at each update (on by default). Off: no card, no fetch.
    pub watch: bool,
    /// The tower's own checkout, where "Look into it" files a finding
    /// (empty: the checkout this tower was built from).
    pub repo: String,
}

impl Default for ClaudeCodeCfg {
    fn default() -> Self {
        Self { watch: true, repo: String::new() }
    }
}

/// `[spaces]` in config.toml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Spaces {
    /// A session the tower opens for a space that isn't standing works in a
    /// git worktree of its repo (see `crate::worktrees`).
    pub worktrees: bool,
    /// The dev ports handed out to those sessions, one each: `"3000-3050"`.
    pub port_range: String,
    /// A space that is ready to close, its sessions all idle this many
    /// hours, is closed by the tower itself. 0 (the default): never; a ready
    /// space waits for the user to close it.
    pub auto_close_hours: u64,
}

impl Default for Spaces {
    fn default() -> Self {
        Self { worktrees: true, port_range: "3000-3050".into(), auto_close_hours: 0 }
    }
}

/// `[agenda]` in config.toml.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Agenda {
    /// A task that failed is sent to its session once more by the tower
    /// itself (at `tower tell decisions|results`). Off: nothing is sent
    /// again unasked; the brain hears of the failure and puts it to the user.
    pub retry_failed: bool,
}

impl Default for Agenda {
    fn default() -> Self {
        Self { retry_failed: true }
    }
}

/// `[queue]` in config.toml: the send queue (`tower queue`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Queue {
    /// A message one session queues for another waits while its receiver
    /// works; when the receiver is a Claude Code session that has been
    /// working longer than this (minutes), it is typed in anyway: Claude
    /// Code keeps what is typed while it works and sends it as its next
    /// message when its turn ends. 0: never (it waits for the turn to end).
    pub busy_deliver_minutes: u64,
}

impl Default for Queue {
    fn default() -> Self {
        Self { busy_deliver_minutes: 10 }
    }
}

/// One `[[setups]]` entry: a project. Its name, the Claude account its
/// sessions run on, what it is (`about`), its repos, and what each repo is
/// in it (`roles`, keyed by the repo as `repos` writes it). `tower launch`
/// opens a space with it; a ticket's draft reads `about` and the roles to
/// pick the repos the ticket needs (`crate::ticket`).
///
/// ```toml
/// [[setups]]
/// name = "EYZFlow"
/// account = "default"
/// about = "the video platform agencies run their media on"
/// repos = ["~/Work/eyz/eyzflow", "~/Work/eyz/eyz-mediaroom-serverless"]
/// roles = { "~/Work/eyz/eyzflow" = "the web app and its API", "~/Work/eyz/eyz-mediaroom-serverless" = "the media backend" }
/// ```
///
/// A table from before (no `about`, no `roles`) reads as one without them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Setup {
    pub name: String,
    pub account: String,
    /// What the project is, in a line.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub about: String,
    /// Folders (`~` allowed), one session each.
    pub repos: Vec<String>,
    /// What each repo is in the project, in a line, by the repo as `repos` has it.
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub roles: std::collections::BTreeMap<String, String>,
}

impl Setup {
    /// What `repo` is in this project (its line in `roles`), matched as
    /// written or as the same folder (`~` made whole, a trailing `/` aside).
    pub fn role_of(&self, repo: &str) -> &str {
        let norm = |r: &str| crate::dispatch::expand(r.trim()).trim_end_matches('/').to_string();
        let want = norm(repo);
        self.roles.get(repo).or_else(|| self.roles.iter().find(|(k, _)| norm(k) == want).map(|(_, v)| v)).map(|v| v.trim()).unwrap_or("")
    }
}

/// `[tell]` in config.toml.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Tell {
    /// `decisions` (only what the user must decide, and direct replies),
    /// `results` (also one receipt when a request is finished) or
    /// `everything` (every note told, as before). See `crate::tell`.
    pub level: crate::tell::Level,
    /// What it says out loud: `off`, `decisions` (a decision, once, and
    /// nothing else) or `replies` (the default: its answers too).
    pub voice: crate::tell::Voice,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Vad {
    /// Speech is louder than the room's noise floor by this factor.
    pub ratio: f32,
    /// ... and at least this loud (RMS, 0..1).
    pub min_rms: f32,
    /// Silence that ends an utterance in hands-free mode.
    pub handsfree_silence_ms: u32,
    /// Silence after speech that ends a press-to-talk take.
    pub ptt_silence_ms: u32,
    /// A press-to-talk take with no speech in this long is dropped.
    pub ptt_no_speech_ms: u32,
    /// The longest take.
    pub max_utterance_ms: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Alerts {
    /// Say so when any agent, on any machine, needs a person.
    pub blocked: bool,
    /// Say so when any agent finishes a turn.
    pub done: bool,
    /// Check other machines this often (seconds; 0: never).
    pub remote_poll_secs: u64,
    /// Put sessions the tower starts in a tab of the Herdr window (they run
    /// hidden otherwise).
    pub show_sessions: bool,
    /// With a space in focus, news from other spaces is held; but an agent
    /// there needing the user still rings the bell and says "<space> needs you".
    pub held_urgent: bool,
    /// A focus ends this many hours after it was set (0: never), so a focus
    /// left on doesn't keep holding other spaces' news for days.
    pub focus_hours: u64,
}

impl Default for Config {
    fn default() -> Self {
        let turbo = data_dir().join("models/ggml-large-v3-turbo-q5_0.bin");
        let base = home().join(".config/sasha/voice/ggml-base.en.bin");
        let whisper_model = if !turbo.exists() && base.exists() { base } else { turbo };
        Self {
            voice: "af_bella".into(),
            speed: 1.05,
            whisper_model,
            language: "en".into(),
            mode: "ptt".into(),
            wake_words: ["hey tower", "okay tower", "ok tower", "tower"].map(String::from).to_vec(),
            stop_words: ["stop", "hush", "quiet", "shut up", "be quiet", "enough"].map(String::from).to_vec(),
            talk_key: "ctrl".into(),
            input_device: String::new(),
            brain: "claude".into(),
            claude_model: None,
            claude_effort: None,
            claude_args: vec![],
            codex_model: String::new(),
            // Measured with the tower's prompt: Terra at its usual xhigh with
            // fast mode beat low and medium effort.
            codex_effort: String::new(),
            codex_service_tier: "priority".into(),
            codex_args: vec![],
            vad: Vad::default(),
            alerts: Alerts::default(),
            lan: Lan::default(),
            sessions: Sessions::default(),
            scoring: crate::scoring::Thresholds::default(),
            question_policy: "normal".into(),
            max_spoken_chars: 900,
            ack: ["Got it.", "Okay.", "Sure."].map(String::from).to_vec(),
            ack_delay_ms: 0,
            narrate: true,
            volume: 1.0,
            voice_on_mac: false,
            alert_cue: true,
            alert_wait_ms: 20_000,
            alert_max_age_secs: 90,
            tell: Tell::default(),
            spaces: Spaces::default(),
            agenda: Agenda::default(),
            queue: Queue::default(),
            brains: Brains::default(),
            prs: PrsCfg::default(),
            drive: Default::default(),
            youtrack: YoutrackCfg::default(),
            findings: FindingsCfg::default(),
            disk: DiskCfg::default(),
            claude_code: ClaudeCodeCfg::default(),
            setups: vec![],
        }
    }
}

impl Default for Vad {
    fn default() -> Self {
        Self {
            ratio: 3.0,
            min_rms: 0.006,
            handsfree_silence_ms: 800,
            ptt_silence_ms: 1400,
            ptt_no_speech_ms: 8000,
            max_utterance_ms: 60_000,
        }
    }
}

/// `[sessions]` in config.toml.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Sessions {
    /// When a Claude session joins a Herdr space that has others, tell every
    /// Claude session there who the others are (`tower introduce`).
    pub introduce: bool,
    /// Start the Claude sessions the tower opens with their task list on
    /// (`CLAUDE_CODE_ENABLE_TODO_TOOLS=1`: Claude Code gives current models
    /// TaskCreate/TaskUpdate only with it), so their progress shows as step N
    /// of M (`crate::progress`). `tower todo-tools on|off`, the panel's Settings.
    pub todo_tools: bool,
    /// The model the Claude sessions the tower opens ask for advice
    /// (`claude --advisor <model>`, as `/advisor <model>` sets it): fable
    /// unless set; "" or "off": none. `tower advisor <model>|off`.
    pub advisor: String,
    /// The model the Claude sessions the tower opens start on (`claude
    /// --model <model>`): each `tower start`, so a launch's, a dispatch's,
    /// the reviewers' and the bug spaces' too, and the planner. "" or
    /// "default": none is passed, the account's own. The towers' own model is
    /// `[brains] model`. `tower session-model <model>`, the panel's Settings;
    /// `--model` on `tower start` and `tower launch` wins for that one.
    pub model: String,
    /// Their effort (`claude --effort <level>`), likewise.
    pub effort: String,
}

impl Sessions {
    /// The model and effort a session is started on: None passes no flag
    /// (the account's own). A value the program wouldn't take (a typo in
    /// config.toml) counts as unset, so no session fails to start on it.
    pub fn runs_on(&self) -> (Option<String>, Option<String>) {
        let of = |v: &str, parse: fn(&str) -> Result<String>, unset: &str| (!is_accounts_own(v)).then(|| parse(v).unwrap_or_else(|_| unset.to_string()));
        (of(&self.model, crate::brains::parse_model, DEFAULT_SESSION_MODEL), of(&self.effort, crate::brains::parse_effort, DEFAULT_SESSION_EFFORT))
    }
}

impl Default for Sessions {
    fn default() -> Self {
        Self { introduce: true, todo_tools: true, advisor: DEFAULT_ADVISOR.into(), model: DEFAULT_SESSION_MODEL.into(), effort: DEFAULT_SESSION_EFFORT.into() }
    }
}

/// The advisor the tower's sessions get unless `[sessions] advisor` says otherwise.
pub const DEFAULT_ADVISOR: &str = "fable";

/// The model and effort the tower's sessions start on unless `[sessions]
/// model` and `effort` say otherwise (the towers' own: `brains::DEFAULT_MODEL`).
pub const DEFAULT_SESSION_MODEL: &str = "claude-opus-5-6";
pub const DEFAULT_SESSION_EFFORT: &str = "xhigh";

/// A `[sessions] model` or `effort` that leaves it to the account.
pub fn is_accounts_own(v: &str) -> bool {
    v.trim().is_empty() || v.trim().eq_ignore_ascii_case("default")
}

/// `[sessions] model` and `effort` now, as `Sessions::runs_on` (the defaults
/// when config.toml can't be read, and in tests, which never read the user's).
pub fn session_model() -> (Option<String>, Option<String>) {
    if cfg!(test) {
        return Sessions::default().runs_on();
    }
    Config::load().map(|c| c.sessions).unwrap_or_default().runs_on()
}

/// What a session is started on, and why, for its receipt.
#[derive(Debug, Clone, PartialEq)]
pub struct RunsOn {
    /// None: no `--model` is passed (the account's own).
    pub model: Option<String>,
    pub effort: Option<String>,
    pub why: &'static str,
}

impl RunsOn {
    /// `set` (`[sessions]`), with what this start asked for (`--model`,
    /// `--effort`; "default": the account's own) before it.
    pub fn of(set: (Option<String>, Option<String>), model: Option<&str>, effort: Option<&str>) -> Result<Self> {
        let asked = |v: Option<&str>, parse: fn(&str) -> Result<String>| v.map(|v| if is_accounts_own(v) { Ok(None) } else { parse(v).map(Some) }).transpose();
        let (m, e) = (asked(model, crate::brains::parse_model)?, asked(effort, crate::brains::parse_effort)?);
        let why = match (&m, &e) {
            (Some(_), Some(_)) => "as asked",
            (Some(_), None) => "the model as asked, the effort as the sessions' setting has it",
            (None, Some(_)) => "the effort as asked, the model as the sessions' setting has it",
            (None, None) => "the sessions' setting: none was asked for",
        };
        Ok(Self { model: m.unwrap_or(set.0), effort: e.unwrap_or(set.1), why })
    }

    /// "Opus 5.6 at xhigh effort", "the account's own model".
    pub fn says(&self) -> String {
        match (&self.model, &self.effort) {
            (None, None) => "the account's own model".into(),
            (None, Some(e)) => format!("the account's own model at {e} effort"),
            (m, e) => crate::brains::on(m.as_deref(), e.as_deref()),
        }
    }
}

#[cfg(test)]
mod advisor_tests {
    use super::*;

    #[test]
    fn the_advisor_is_over_from_5_january_2027_unless_its_switch_keeps_it() {
        assert_eq!(ADVISOR_ENDS_MS, (20_809 + 14) * 86_400_000, "14 days after 22 December 2026, day 20,809 since 1970");
        assert!(!advisor_over(ADVISOR_ENDS_MS - 1, false));
        assert!(advisor_over(ADVISOR_ENDS_MS, false));
        assert!(!advisor_over(ADVISOR_ENDS_MS, true));
    }
}

/// An `[sessions] advisor` value as a model, None for "", "off" or "none".
pub fn advisor_of(v: &str) -> Option<String> {
    let v = v.trim();
    (!v.is_empty() && !["off", "none"].contains(&v.to_ascii_lowercase().as_str())).then(|| v.to_string())
}

/// When Claude Code's advisor turns off for claude.ai subscriptions and
/// Console accounts: 5 January 2027, 0:00 UTC (code.claude.com/docs/en/advisor).
pub const ADVISOR_ENDS_MS: u64 = 1_799_107_200_000;

/// Whether the advisor is over at `now`. What `--advisor` does from then on
/// isn't documented, and an advisor Claude Code doesn't accept stops it at
/// its start ("… cannot be used as an advisor", exit 1): a session the tower
/// opens or resumes then goes without. `kept`: Claude Code's own switch to
/// keep it, `CLAUDE_CODE_ENABLE_DEPRECATED_ADVISOR=1`.
pub fn advisor_over(now: u64, kept: bool) -> bool {
    now >= ADVISOR_ENDS_MS && !kept
}

/// Claude Code's own switch to keep its advisor (`advisor_over`).
pub const KEEP_ADVISOR: &str = "CLAUDE_CODE_ENABLE_DEPRECATED_ADVISOR";

/// Whether the tower's own environment has `KEEP_ADVISOR` on. Herdr starts
/// what it opens in an environment of its own, so the tower puts the switch
/// on each start line: a session's (`accounts::session_env`), and a tower's
/// own (`brain`, `plans::tower_env`), whose `tower start` reads it here.
pub fn advisor_kept() -> bool {
    !cfg!(test) && std::env::var(KEEP_ADVISOR).is_ok_and(|v| v == "1")
}

/// `advisor_over` now, with the switch as the tower's own environment has it.
pub fn advisor_is_over() -> bool {
    !cfg!(test) && advisor_over(crate::history::now_ms(), advisor_kept())
}

/// `[sessions] advisor` now (none once it is over; fable when config.toml can't be read; always
/// fable in tests, which never read the user's config).
pub fn advisor() -> Option<String> {
    if cfg!(test) {
        return advisor_of(DEFAULT_ADVISOR);
    }
    if advisor_is_over() {
        return None;
    }
    advisor_of(&Config::load().map(|c| c.sessions.advisor).unwrap_or_else(|_| DEFAULT_ADVISOR.into()))
}

/// `[sessions] todo_tools` now (on when config.toml can't be read; always
/// on in tests, which never read the user's config).
pub fn todo_tools() -> bool {
    if cfg!(test) {
        return true;
    }
    Config::load().map(|c| c.sessions.todo_tools).unwrap_or(true)
}

/// The phone API, for the Android app (docs/mobile-api.md).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Lan {
    /// Off unless turned on (`tower phone enable`).
    pub enabled: bool,
    pub port: u16,
    /// The address to listen on: `auto` (this Mac's address on the local
    /// network, the one its default route uses) or an IP of this Mac.
    pub bind: String,
    /// Listen on an address that isn't private (10/8, 172.16/12, 192.168/16,
    /// 100.64/10, link-local). Leave off.
    pub allow_public: bool,
    /// Also listen on this Mac's Tailscale address (100.64/10), while
    /// Tailscale runs: `auto` (the default) or `off`.
    pub tailscale: String,
    /// `[lan.networks]`: the names the user gave the networks this Mac is
    /// on, by range (the /24 of its address there): `"10.10.30" = "Office"`
    /// (`tower phone network name "Office"`, or Settings > Phone).
    #[serde(skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub networks: std::collections::BTreeMap<String, String>,
    /// Be found by name on the local network (Bonjour: `_herdr-tower._tcp`
    /// on the LAN listener's interface), so a paired phone finds this Mac on
    /// whatever Wi-Fi both are on. On by default.
    pub bonjour: bool,
    /// The name it is found by; empty: this Mac's name (Sharing's Computer Name).
    #[serde(skip_serializing_if = "String::is_empty")]
    pub bonjour_name: String,
}

impl Default for Lan {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 7843,
            bind: "auto".into(),
            allow_public: false,
            tailscale: "auto".into(),
            networks: Default::default(),
            bonjour: true,
            bonjour_name: String::new(),
        }
    }
}

impl Default for Alerts {
    fn default() -> Self {
        Self { blocked: true, done: false, remote_poll_secs: 15, show_sessions: true, held_urgent: true, focus_hours: 8 }
    }
}

impl Config {
    pub fn load() -> Result<Self> {
        let path = config_file();
        Self::from_text(&read_text(&path)?).with_context(|| format!("reading {}", path.display()))
    }

    /// The settings as config.toml has them now, for what reads them while
    /// it runs (the daemon's looks, every few seconds). A file that doesn't
    /// read just then (a hand edit saved with a typo, a write caught half
    /// way) keeps the last settings that did read, never the defaults: the
    /// defaults close spaces by themselves, send failed tasks again and
    /// start a brain per space, and the user may have turned those off. So
    /// does a file that said something and is empty or gone all at once.
    pub fn live() -> Self {
        static LAST: std::sync::Mutex<(Option<Config>, bool)> = std::sync::Mutex::new((None, false));
        let (last, said) = &mut *LAST.lock().unwrap_or_else(|e| e.into_inner());
        Self::looked(read_text(&config_file()), last, said)
    }

    /// `live`, of the file's text. `said`: it held something before.
    fn looked(text: Result<String>, last: &mut Option<Config>, said: &mut bool) -> Self {
        let read = text.and_then(|t| {
            if t.trim().is_empty() && *said {
                anyhow::bail!("config.toml is empty or gone all at once");
            }
            let cfg = Self::from_text(&t).context("reading config.toml")?;
            *said |= !t.trim().is_empty();
            Ok(cfg)
        });
        Self::kept(read, last)
    }

    /// `live`, of a read and the last one that worked (before any did: the defaults).
    fn kept(read: Result<Self>, last: &mut Option<Config>) -> Self {
        match read {
            Ok(cfg) => {
                *last = Some(cfg.clone());
                cfg
            }
            Err(e) => {
                eprintln!("[config] {e:#}; keeping the settings as they last read");
                // Never read yet: the defaults. Either way nothing is merged or driven on a setting that can't be read.
                let mut cfg = last.clone().unwrap_or_default();
                (cfg.prs.unread, cfg.drive.unread) = (true, true);
                cfg
            }
        }
    }

    /// The settings a config.toml's text holds. The brains' model and
    /// effort are `[brains] model` and `effort`; a file that says neither
    /// but still has the older `claude_model` / `claude_effort` keeps what
    /// those say; with none of them, the defaults.
    pub fn from_text(text: &str) -> Result<Self> {
        let mut cfg: Config = toml::from_str(text)?;
        let raw: toml::Value = toml::from_str(text)?;
        let said = |key: &str| raw.get("brains").and_then(|b| b.get(key)).and_then(|v| v.as_str()).is_some_and(|s| !s.trim().is_empty());
        let old = |v: &Option<String>| v.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(String::from);
        let defaults = Brains::default();
        match (said("model"), old(&cfg.claude_model)) {
            (true, _) => cfg.brains.model = cfg.brains.model.trim().to_string(),
            (false, Some(m)) => (cfg.brains.model, cfg.brains.model_from_old_key) = (m, true),
            (false, None) => cfg.brains.model = defaults.model,
        }
        match (said("effort"), old(&cfg.claude_effort)) {
            (true, _) => cfg.brains.effort = cfg.brains.effort.trim().to_string(),
            (false, Some(e)) => (cfg.brains.effort, cfg.brains.effort_from_old_key) = (e, true),
            (false, None) => cfg.brains.effort = defaults.effort,
        }
        cfg.prs.auto_merge_said = raw.get("prs").and_then(|p| p.get("auto_merge")).is_some();
        if let Some(old) = cfg.prs.auto_merge_low_risk.filter(|_| !cfg.prs.auto_merge_said) {
            cfg.prs.auto_merge = old;
        }
        Ok(cfg)
    }

    /// Writes the defaults, commented, unless a config exists.
    pub fn write_default_if_missing() -> Result<bool> {
        let path = config_file();
        if path.exists() {
            return Ok(false);
        }
        write_text(&path, &format!("# herder-tower settings. Restart with `tower restart` after a change.\n\n{}", new_file()?))?;
        Ok(true)
    }
}

/// The defaults as a new config.toml has them. What lets the tower merge by
/// itself isn't among them: only the user's word switches that on.
fn new_file() -> Result<String> {
    let text = toml::to_string_pretty(&Config::default())?;
    Ok(text.lines().filter(|l| l.trim() != "auto_merge = true").map(|l| format!("{l}\n")).collect())
}

/// Sets `key = <value>` under `[table]` in a config.toml's text, keeping
/// the rest as it is (comments, order, the other tables). `value` is
/// written as given: a TOML value (`true`, `"high"`). The table is added at
/// the end when the file has none.
pub fn with_table_key(text: &str, table: &str, key: &str, value: &str) -> String {
    let line = format!("{key} = {value}");
    let header = format!("[{table}]");
    let is_header = |l: &str| l.split('#').next().unwrap_or("").trim() == header;
    // Where a table's last key ends: before the blank lines and the comments that lead into the next one.
    let end = |out: &[String]| out.iter().rposition(|l| !l.trim().is_empty() && !l.trim().starts_with('#')).map(|i| i + 1).unwrap_or(out.len());
    let mut out: Vec<String> = vec![];
    let (mut inside, mut done, mut saw) = (false, false, false);
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            if inside && !done {
                out.insert(end(&out), line.clone());
                done = true;
            }
            inside = !done && is_header(t);
            saw |= inside;
        } else if inside && !done && !t.starts_with('#') && t.split('=').next().map(str::trim) == Some(key) {
            out.push(line.clone());
            done = true;
            continue;
        }
        out.push(l.to_string());
    }
    if inside && !done {
        out.insert(end(&out), line.clone());
        done = true;
    }
    if !saw && !done {
        if out.last().is_some_and(|l| !l.trim().is_empty()) {
            out.push(String::new());
        }
        out.push(header);
        out.push(line);
    }
    out.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_that_stops_reading_keeps_what_the_user_turned_off() {
        // The user turned off the three things the tower does by itself.
        let off = Config::from_text("[spaces]\nauto_close_hours = 0\n\n[agenda]\nretry_failed = false\n\n[brains]\nper_space = false\n").unwrap();
        let mut last = None;
        let now = Config::kept(Ok(off), &mut last);
        assert_eq!((now.spaces.auto_close_hours, now.agenda.retry_failed, now.brains.per_space), (0, false, false));
        // A hand edit saved with a typo: the next look still has them off (the defaults are 24, true, true).
        let broken = Config::from_text("[spaces]\nauto_close_hours = 0\nvoice = \n");
        assert!(broken.is_err());
        let now = Config::kept(broken, &mut last);
        assert_eq!((now.spaces.auto_close_hours, now.agenda.retry_failed, now.brains.per_space), (0, false, false));
        let d = Config::default();
        assert_eq!((d.spaces.auto_close_hours, d.agenda.retry_failed, d.brains.per_space), (0, true, true), "a ready space waits for the user");
        // Fixed, with other words: those hold from then on.
        let now = Config::kept(Config::from_text("[spaces]\nauto_close_hours = 48\n"), &mut last);
        assert_eq!((now.spaces.auto_close_hours, last.as_ref().map(|c| c.spaces.auto_close_hours)), (48, Some(48)));
    }

    /// Only an "on" in the file switches auto-merge on, and only while the file can be read.
    #[test]
    fn nothing_is_merged_on_settings_that_cant_be_read_or_say_nothing() {
        use crate::prscore::Reach;
        let reach = |t: &str, nobody: bool| Config::from_text(t).unwrap().prs.reach(nobody);
        // Nothing said, or a file cut off before [prs].
        for text in ["", "\n", "# herder-tower settings.\n", "voice = \"af_bella\"\n", "[prs]\n"] {
            assert_eq!((reach(text, true), reach(text, false)), (Reach::Off, Reach::Asked { low_risk: false }), "{text:?}");
        }
        assert_eq!(reach("[prs]\nauto_merge = true\n", true), Reach::On);
        // A fresh install's file says it.
        assert_eq!(reach(&toml::to_string_pretty(&Config::default()).unwrap(), true), Reach::On);
        let (on, off, old) = ("[prs]\nauto_merge = true\n\n[spaces]\nauto_close_hours = 0\n", "[prs]\nauto_merge = false\n", "[prs]\nauto_merge_low_risk = true\n");
        let bad = || -> [Result<String>; 4] { [Ok(String::new()), Ok("[prs\n".into()), Ok("voice = \n".into()), Err(anyhow::anyhow!("Permission denied"))] };
        for (text, then, meanwhile) in [(on, Reach::On, Reach::Off), (off, Reach::Off, Reach::Off), (old, Reach::Asked { low_risk: true }, Reach::Asked { low_risk: false })] {
            for (n, no) in bad().into_iter().enumerate() {
                let (mut last, mut said) = (None, false);
                assert_eq!(Config::looked(Ok(text.into()), &mut last, &mut said).prs.reach(false), then, "{text}");
                let now = Config::looked(no, &mut last, &mut said);
                assert_eq!(now.prs.reach(false), meanwhile, "{text} then no. {n}");
                assert_eq!(now.spaces.auto_close_hours, last.as_ref().unwrap().spaces.auto_close_hours, "the rest as it was last");
                assert_eq!(Config::looked(Ok(text.into()), &mut last, &mut said).prs.reach(false), then, "it reads again");
            }
        }
        // Never read since the start.
        for no in bad() {
            let now = Config::looked(no, &mut None, &mut false);
            assert_eq!((now.prs.reach(true), now.prs.reach(false)), (Reach::Off, Reach::Asked { low_risk: false }));
        }
        // No file from the start on: the defaults, and no error at every look.
        let (mut last, mut said) = (None, false);
        assert!((0..2).all(|_| !Config::looked(Ok(String::new()), &mut last, &mut said).prs.unread));
    }

    /// Whoever reads while a setting is changed finds the old file or the new one.
    #[test]
    fn a_change_of_the_settings_is_never_half_written() {
        let dir = std::env::temp_dir().join(format!("tower-config-whole-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (path, link) = (dir.join("config.toml"), dir.join("link.toml"));
        std::fs::write(&path, "[prs]\nauto_merge = false\n").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&path, &link).unwrap();
        std::fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600)).unwrap();
        for (by, on) in [(&link, true), (&path, false)] {
            // Somebody has it open while it changes: what they read is the old one, whole.
            let (before, mut open) = (std::fs::read_to_string(&path).unwrap(), std::fs::File::open(&path).unwrap());
            assert!(set_auto_merge(by, on).unwrap());
            let mut read = String::new();
            std::io::Read::read_to_string(&mut open, &mut read).unwrap();
            assert_eq!(read, before);
            assert_eq!(std::fs::read_to_string(&path).unwrap(), format!("[prs]\nauto_merge = {on}\n"));
        }
        assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink(), "a link stays one");
        assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&path).unwrap().permissions()) & 0o777, 0o600);
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "nothing left beside it");
        // One that can't be read isn't written over.
        std::fs::write(&path, [0xff, 0xfe, b'x']).unwrap();
        assert!(set_auto_merge(&path, true).is_err() && std::fs::read(&path).unwrap() == [0xff, 0xfe, b'x']);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_message_goes_into_a_busy_session_after_ten_minutes_unless_set_otherwise() {
        assert_eq!(Config::default().queue.busy_deliver_minutes, 10);
        assert_eq!(Config::from_text("[queue]\nbusy_deliver_minutes = 0\n").unwrap().queue.busy_deliver_minutes, 0, "0: never");
        assert_eq!(Config::from_text("[queue]\nbusy_deliver_minutes = 30\n").unwrap().queue.busy_deliver_minutes, 30);
        assert_eq!(Config::from_text("voice = \"af_bella\"\n").unwrap().queue.busy_deliver_minutes, 10, "a file from before has the default");
    }

    /// A config.toml as an install from before the brains' own table has it.
    const OLD: &str = "# herder-tower settings.\n\nvoice = \"af_bella\"\nbrain = \"claude\"\nclaude_args = []\ncodex_args = []\n\n[vad]\nratio = 3.0\n\n[alerts]\nblocked = true # say so\n\n[[setups]]\nname = \"web\"\naccount = \"orca\"\nrepos = [\"~/w/web\"]\n";

    #[test]
    fn a_file_that_says_nothing_gets_the_defaults() {
        let cfg = Config::from_text(OLD).unwrap();
        assert_eq!((cfg.brains.model.as_str(), cfg.brains.effort.as_str(), cfg.brains.per_space), ("claude-opus-5-5", "high", true));
        assert!(!cfg.brains.model_from_old_key && !cfg.brains.effort_from_old_key);
        assert_eq!(cfg.brain, "claude", "which program the brain is stays its own key");
        // No file at all: the same.
        let none = Config::default();
        assert_eq!((none.brains.model.as_str(), none.brains.effort.as_str(), none.brains.per_space), ("claude-opus-5-5", "high", true));
        // The defaults as a new install writes them say so in the file, and never the older keys.
        let written = toml::to_string_pretty(&Config::default()).unwrap();
        assert!(written.contains("[brains]\nper_space = true\nmodel = \"claude-opus-5-5\"\neffort = \"high\""), "{written}");
        assert!(!written.contains("claude_model") && !written.contains("claude_effort") && !written.contains("old_key"), "{written}");
        assert_eq!(Config::from_text(&written).unwrap().brains, Brains::default());
    }

    #[test]
    fn the_older_keys_are_kept_until_the_brains_table_says_otherwise() {
        let old = OLD.replace("claude_args = []", "claude_model = \"sonnet\"\nclaude_effort = \"medium\"\nclaude_args = []");
        let cfg = Config::from_text(&old).unwrap();
        assert_eq!((cfg.brains.model.as_str(), cfg.brains.effort.as_str()), ("sonnet", "medium"), "what the file says is kept");
        assert!(cfg.brains.model_from_old_key && cfg.brains.effort_from_old_key);
        // The picker's choice wins, key by key.
        let picked = with_table_key(&old, "brains", "model", "\"claude-fable-5-2\"");
        let cfg = Config::from_text(&picked).unwrap();
        assert_eq!((cfg.brains.model.as_str(), cfg.brains.effort.as_str()), ("claude-fable-5-2", "medium"));
        assert!(!cfg.brains.model_from_old_key && cfg.brains.effort_from_old_key);
        // An empty value says nothing.
        let empty = OLD.replace("claude_args = []", "claude_model = \"\"\nclaude_args = []") + "\n[brains]\nmodel = \" \"\n";
        let cfg = Config::from_text(&empty).unwrap();
        assert_eq!((cfg.brains.model.as_str(), cfg.brains.model_from_old_key), ("claude-opus-5-5", false));
    }

    #[test]
    fn a_key_is_set_in_its_table_and_the_rest_of_the_file_stays() {
        // No table yet: added at the end, after everything else.
        let a = with_table_key(OLD, "brains", "model", "\"claude-sonnet-5-5\"");
        assert!(a.starts_with(OLD.trim_end()), "{a}");
        assert!(a.ends_with("\n[brains]\nmodel = \"claude-sonnet-5-5\"\n"), "{a}");
        // A second key joins the table; the first is changed in its place.
        let b = with_table_key(&a, "brains", "effort", "\"xhigh\"");
        assert!(b.ends_with("\n[brains]\nmodel = \"claude-sonnet-5-5\"\neffort = \"xhigh\"\n"), "{b}");
        let c = with_table_key(&b, "brains", "model", "\"claude-haiku-5-5\"");
        assert!(c.ends_with("\n[brains]\nmodel = \"claude-haiku-5-5\"\neffort = \"xhigh\"\n"), "{c}");
        let d = with_table_key(&c, "brains", "per_space", "false");
        let cfg = Config::from_text(&d).unwrap();
        assert_eq!((cfg.brains.model.as_str(), cfg.brains.effort.as_str(), cfg.brains.per_space), ("claude-haiku-5-5", "xhigh", false));
        // Nothing else was lost: the comment, the other tables, the setups.
        assert!(d.contains("# herder-tower settings.") && d.contains("blocked = true # say so"));
        assert_eq!((cfg.voice.as_str(), cfg.brain.as_str(), cfg.vad.ratio, cfg.setups.len(), cfg.setups[0].name.as_str()), ("af_bella", "claude", 3.0, 1, "web"));
        // A table in the middle of the file: the key lands in it, not in the next one.
        let mid = "[brains]\nper_space = false\n\n# the phone\n[lan]\nenabled = true\n";
        let e = with_table_key(mid, "brains", "model", "\"x\"");
        assert_eq!(e, "[brains]\nper_space = false\nmodel = \"x\"\n\n# the phone\n[lan]\nenabled = true\n");
        // A key of the same name in another table, or commented out, is left alone.
        let other = "[tell]\nlevel = \"results\"\n\n[brains] # the towers\n# model = \"old\"\neffort = \"low\"\n";
        let f = with_table_key(other, "brains", "model", "\"y\"");
        assert_eq!(f, "[tell]\nlevel = \"results\"\n\n[brains] # the towers\n# model = \"old\"\neffort = \"low\"\nmodel = \"y\"\n");
        assert_eq!(with_table_key("", "brains", "per_space", "true"), "[brains]\nper_space = true\n");
    }

    /// Driven only while the file says exactly `[drive] enabled = true`, and can be read.
    #[test]
    fn driving_is_off_unless_the_file_says_so_now() {
        let on = "[drive]\nenabled = true\n";
        for t in [
            "", "voice = \"af_bella\"\n", "voice = \"af_bella\"\n\n[driv", "[drive]\n", "[drive]\nenable = true\n", "[drives]\nenabled = true\n", "[drive]\nenabled = \"true\"\n", "[drive]\nenabled = 1\n", "[drive]\nenabled = false\n",
            "[drive]\nnotes_per_day = 5\n", "enabled = true\n", "[lan]\nenabled = true\n", "[prs]\nauto_merge = true\n",
        ] {
            assert!(!Config::looked(Ok(t.into()), &mut None, &mut false).drive.drives(), "{t:?}");
            // Nor once it was on: what the file says now counts.
            let (mut last, mut said) = (None, false);
            assert!(Config::looked(Ok(on.into()), &mut last, &mut said).drive.drives());
            assert!(!Config::looked(Ok(t.into()), &mut last, &mut said).drive.drives(), "on before: {t:?}");
        }
        let (mut last, mut said) = (None, false);
        assert!(Config::looked(Ok(on.into()), &mut last, &mut said).drive.drives());
        let gone = Config::looked(Err(anyhow::anyhow!("no permission")), &mut last, &mut said).drive;
        assert!(!gone.drives() && gone.enabled, "held, and still known as driven: no space is ready to close for it");
        assert!(Config::looked(Ok(on.into()), &mut last, &mut said).drive.drives(), "it reads again");
        // `tower drive on`, and what a new file says.
        assert!(Config::from_text(&with_table_key("", "drive", "enabled", "true")).unwrap().drive.drives());
        assert!(!Config::from_text(&new_file().unwrap()).unwrap().drive.drives());
        assert_eq!(Config::from_text("[drive]\nnotes_per_day = 5\n").unwrap().drive.notes_per_day, 5);
    }

    /// Nor is merging switched on by a file nobody has written: a new one leaves it to the card that asks the user.
    #[test]
    fn a_new_file_switches_no_merging_on() {
        use crate::prscore::Reach;
        let text = new_file().unwrap();
        let cfg = Config::from_text(&text).unwrap();
        assert_eq!(cfg.prs.reach(false), Reach::Asked { low_risk: false }, "{text}");
        assert_eq!((cfg.prs.reach(true), cfg.prs.impact_roots), (Reach::Off, PrsCfg::default().impact_roots));
        for t in ["", "[prs]\n", "[pr]\nauto_merge = true\n", "[prs]\nauto_merg = true\n", "[prs]\nauto_merge = false\n", "[prs]\nauto_merge = \"true\"\n"] {
            assert!(!Config::looked(Ok(t.into()), &mut None, &mut false).prs.reach(false).merges(), "{t:?}");
        }
    }

    #[test]
    fn an_old_off_of_auto_merge_stays_off() {
        let on = |t: &str| Config::from_text(t).unwrap().prs.auto_merge;
        assert!(on("") && on("[prs]\nimpact_roots = []\n"));
        assert!(!on("[prs]\nauto_merge_low_risk = false\n") && !on("[prs]\nauto_merge = false\n"));
        // `tower automerge on` writes the new name beside an old off.
        let new = with_table_key("[prs]\nauto_merge_low_risk = false\n", "prs", "auto_merge", "true");
        assert!(on(&new) && new.contains("auto_merge_low_risk = false"), "{new}");
    }
}

#[cfg(test)]
mod sealed_tests {
    use super::*;

    /// A click test once typed into the user's running tower, through the
    /// installed `tower`. Whatever a test starts is a stand-in, or nowhere.
    #[test]
    fn no_test_starts_a_program_of_the_users_or_touches_their_folders() {
        let installed = home().join(".local/bin/tower");
        for (p, given) in [
            (tower_bin(), "HERDER_TOWER_BIN"),
            (this_program().unwrap(), "HERDER_TOWER_BIN"),
            (hc_bin(), "HERDER_TOWER_HC"),
            (herdr_app_bin(), "HERDER_TOWER_HERDR_APP"),
            (crate::prs::gh_bin(), "HERDER_TOWER_GH"),
            (crate::accounts::cca_bin().unwrap_or_else(|| "/nonexistent/cca".into()), "TOWER_CCA"),
            (crate::daemon::lan::tailscale::find_cli().unwrap_or_else(|| "/nonexistent/tailscale".into()), "HERDER_TOWER_TAILSCALE"),
        ] {
            assert!(!same_program(&p, &installed), "{} is the installed tower", p.display());
            assert!(std::env::var_os(given).is_some() || !p.exists(), "{} would really run", p.display());
        }
        for (dir, users) in [(state_dir(), ".local/state/herder-tower"), (data_dir(), ".local/share/herder-tower"), (config_dir(), ".config/herder-tower")] {
            assert!(!same_program(&dir, &home().join(users)), "{} is the user's", dir.display());
        }
    }

    #[test]
    fn a_link_to_the_installed_tower_is_the_installed_tower() {
        let dir = std::env::temp_dir().join(format!("herder-tower-same-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (real, link, other) = (dir.join("tower"), dir.join("link"), dir.join("other"));
        std::fs::write(&real, "").unwrap();
        std::fs::write(&other, "").unwrap();
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert!(same_program(&link, &real) && same_program(&real, &real));
        assert!(!same_program(&other, &real) && !same_program(&dir.join("none"), &real));
    }
}
