//! `tower daemon`: the ears, the mouth and the radar, behind a Unix socket.

pub mod acts;
pub mod agendas;
mod arrived;
mod aside;
pub mod automerge;
pub mod askback;
pub mod asks;
pub mod brains;
pub mod card;
mod book;
pub mod claude_code;
pub mod decisions;
mod desk;
mod failed;
pub mod failover;
pub mod goals;
pub mod herdr;
pub mod hotkey;
pub mod introduce;
pub mod lan;
pub mod merges;
pub mod mic;
pub mod missions;
pub mod narrate;
pub mod owners;
pub mod plans;
pub mod progress;
pub mod queue;
pub mod releases;
pub mod reopen;
mod restart;
pub mod reviews;
pub mod running;
pub mod sendq;
mod describe;
mod disk;
mod gist;
pub mod fixes;
pub mod sessions;
pub mod state;
pub mod stt;
pub mod timing;
pub mod tts;
pub mod typed;
pub mod unread;
pub mod watch;
pub mod named;
mod word;
pub mod youtrack;

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::Arc;
use std::sync::mpsc::channel;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result};

use crate::brain;
use crate::config::{self, Config};
use crate::protocol::{Request, Response};
use crate::text;
use state::{Shared, State};

#[derive(Clone)]
struct Daemon {
    cfg: Config,
    shared: Shared,
    mouth: tts::Mouth,
    narrator: narrate::Narrator,
    ears: mic::Ears,
    watches: watch::Watches,
    lan: lan::Lan,
    asks: asks::Asks,
    sendq: sendq::SendQueue,
    prs: crate::prs::Prs,
    agendas: agendas::Agendas,
    introducer: introduce::Introducer,
    decisions: decisions::Decisions,
    missions: missions::Missions,
    brains: brains::Brains,
    acts: acts::Acts,
    plans: plans::Plans,
    reviews: reviews::Reviews,
    failover: failover::Failover,
    running: running::Running,
}

pub fn run() -> Result<()> {
    let mut cfg = Config::load()?;
    // What the looks fall back on, should the file stop reading while this runs.
    let _ = Config::live();
    // Without its voice (`tts::voiceless`, a daemon in a sandbox): nothing
    // listens either, whatever its config says.
    let voiceless = tts::voiceless();
    if voiceless {
        (cfg.mode, cfg.talk_key) = ("off".into(), "off".into());
    }
    std::fs::create_dir_all(config::state_dir())?;
    let sock = config::socket_path();
    if crate::protocol::is_running() {
        anyhow::bail!("the tower's voice is already running ({})", sock.display());
    }
    let _ = std::fs::remove_file(&sock);
    // From here on it knows what it typed itself.
    typed::remembers_since();

    let model_name = cfg.whisper_model.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let shared = Shared::new(State::new(&cfg.mode, &cfg.voice, &model_name));
    let hub = std::sync::Arc::new(lan::hub::Hub::default());
    // What only the user can decide, one decision each, as the last run left them.
    let decisions = decisions::Decisions::open(shared.clone());
    let asks = asks::Asks::new(shared.clone(), hub.clone(), &cfg.question_policy).stored_at(asks::Asks::path_at_start()).with_decisions(decisions.clone());
    // (Before any card closes: an answer that is noted there as going in isn't its card's to give back.)
    decisions.noted_there(&asks.noted());
    if !voiceless {
        eprintln!("[tower] loading Kokoro ({}) ...", cfg.voice);
    }
    let mouth = tts::start(
        tts::Settings {
            voice: cfg.voice.clone(),
            speed: cfg.speed,
            volume: cfg.volume,
            acks: cfg.ack.clone(),
            cue: cfg.alert_cue,
            alert_wait: Duration::from_millis(cfg.alert_wait_ms),
            alert_max_age: Duration::from_secs(cfg.alert_max_age_secs),
            on_mac: cfg.voice_on_mac,
            says: cfg.tell.voice,
        },
        shared.clone(),
        hub.clone(),
    )?;
    let narrator = narrate::Narrator::start(cfg.narrate, mouth.clone(), cfg.max_spoken_chars);
    // The brains: the main one and each space's own. The radar tells of them
    // as it sees them, so this comes before its first look.
    let brains = brains::Brains::start(shared.clone(), narrator.clone());
    let (utt_tx, utt_rx) = channel();
    if voiceless {
        // No Whisper: a take (there is none without a microphone) would go nowhere.
        drop(utt_rx);
    } else {
        eprintln!("[tower] loading Whisper ...");
        stt::start(
            stt::Settings {
                model: cfg.whisper_model.clone(),
                language: cfg.language.clone(),
                wake_words: cfg.wake_words.clone(),
                stop_words: cfg.stop_words.clone(),
                ack: ack_delay(&cfg),
            },
            utt_rx,
            shared.clone(),
            mouth.clone(),
        )?;
    }
    // The PRs sessions open: every change goes to the phones (`pr` event),
    // and those that wait for a merge are one decision per repo and space.
    let prs = crate::prs::Prs::open_daemon();
    // One found while the reviews can't be read (or before they are) is taken in later: it would get no reviewer.
    prs.hold_new(Box::new(|| reviews::running().map_or(Some("the reviews aren't read yet".into()), |r| r.waits())));
    // Before anyone hears of them: a review's word kept by an older tower lacks what this one reads of it.
    reviews::bring(&prs, &crate::reviews::path());
    {
        let (hub, decisions, all, waits) = (hub.clone(), decisions.clone(), prs.clone(), asks.clone());
        prs.on_change(Box::new(move |op, pr| {
            hub.broadcast("pr", serde_json::json!({ "op": op, "pr": pr.view() }));
            // A PR found in a space with review on gets its reviewer (first: a PR the
            // tower will merge itself waits on it, and is no decision meanwhile); one
            // that closed ends its review.
            if let Some(r) = reviews::running() {
                r.pr_changed(op, pr);
            }
            sync_merges(&decisions, &all);
            // A wait for a merge whose card is there now goes into it.
            waits.fold_waits_into_merges();
        }));
    }
    let lan = lan::Lan::new(lan::Ctx {
        shared: shared.clone(),
        mouth: mouth.clone(),
        hub: hub.clone(),
        stt: utt_tx.clone(),
        asks: asks.clone(),
        prs: prs.clone(),
    });
    let ears = mic::start(cfg.mode.clone(), cfg.input_device.clone(), cfg.vad.clone(), shared.clone(), mouth.clone(), utt_tx)?;
    hotkey::start(&cfg.talk_key, ears.clone(), shared.clone(), mouth.clone());
    let watches = watch::Watches::default();
    // Before anything looks at the sessions: those in the middle of a restart are held.
    restart::hold_again();
    watch::start(shared.clone(), mouth.clone(), cfg.alerts.clone(), watches.clone(), asks.clone(), decisions.clone());
    {
        let asks = asks.clone();
        aside::start(move |address| drop(asks.refresh(address)));
    }
    // The cards the last run left are decisions again by now, and so are the
    // PRs that wait: what is open at the start was told before, and isn't again.
    sync_merges(&decisions, &prs);
    decisions.told_all();
    // A decision back from hold is said as a raise is: by its first session.
    {
        let watches = watches.clone();
        decisions.on_back(move |d, line| {
            // (One that is over has none any more: whose question it was.)
            let address = d.sessions.first().map(|w| &w.address).or(d.asked_by.first()).cloned().unwrap_or_default();
            watches.raise(&address, line);
        });
    }
    // An answer no session is there for: the tower that raised its card hears so, else its space's.
    decisions.on_nobody(|name, d, note| name.map_or_else(|| brains::note(d.space.as_deref(), note, true), |name| brains::note_named(name, note)));
    decisions.start();
    // Words that were being read when the daemon stopped: nobody reads them on, so their cards stay open.
    askback::resume(&decisions, |space, text| brains::note(space, text, true));

    let listener = UnixListener::bind(&sock).with_context(|| format!("listening on {}", sock.display()))?;
    eprintln!("[tower] ready on {} (mode {})", sock.display(), cfg.mode);
    load_screenshots(&shared);
    shared.update(|s| s.behaviors = crate::behaviors::Store::open().summary());
    // How much the user is told, and what the sessions of each space wrote to each other.
    {
        let (level, threads) = (crate::tell::level(), crate::peers::threads(&crate::history::load()));
        eprintln!("[tower] telling the user: {level}");
        shared.update(|s| {
            s.tell_level = level.word().into();
            s.threads = threads;
        });
    }
    {
        let shared = shared.clone();
        thread::Builder::new().name("screenshots".into()).spawn(move || {
            loop {
                let n = crate::screenshots::prune(&crate::screenshots::dir(), crate::screenshots::KEEP);
                if n > 0 {
                    eprintln!("[tower] removed {n} screenshot(s) older than 30 days");
                    load_screenshots(&shared);
                }
                thread::sleep(Duration::from_secs(6 * 3600));
            }
        })?;
    }
    // A history grown large is compacted (the whole file kept aside).
    match crate::history::compact(&crate::history::path(), 16 << 20, 20_000) {
        Ok(0) => {}
        Ok(n) => eprintln!("[tower] history: {n} old entries moved aside"),
        Err(e) => eprintln!("[tower] history: couldn't compact it: {e}"),
    }
    // A hand edit of `[tell]` in config.toml reaches the state and the mouth without a command.
    {
        let (shared, mouth) = (shared.clone(), mouth.clone());
        thread::Builder::new().name("tell".into()).spawn(move || {
            let mut was = (crate::tell::level(), crate::tell::voice());
            let mut round: u64 = 0;
            loop {
                thread::sleep(Duration::from_secs(2));
                round += 1;
                // The behaviors as their files have them now: seeded after this started (an
                // install, `tower up`), or changed by hand. Every ten seconds.
                if round.is_multiple_of(5) {
                    state::follow_behaviors(&shared, crate::behaviors::Store::open().summary());
                }
                let now = (crate::tell::level(), crate::tell::voice());
                if now.0 != was.0 {
                    shared.update(|s| s.tell_level = now.0.word().into());
                }
                if now.1 != was.1 && now.1 != mouth.voice() {
                    eprintln!("[tell] voice: {} (config.toml changed)", now.1);
                    let _ = mouth.set_voice(now.1);
                }
                was = now;
            }
        })?;
    }
    // What agent sessions' hooks left while no daemon ran.
    let spooled = sessions::registry().take_spool(&sessions::spool_path());
    if spooled > 0 {
        eprintln!("[sessions] {spooled} hook event(s) from while the voice was down");
    }
    let sendq = sendq::SendQueue::open();
    {
        // What the queue delivers is watched; what it has to say goes through the radar's outbox.
        let (tell, watch) = (watches.clone(), watches.clone());
        sendq::wire(sendq::Wiring {
            tell: Box::new(move |note| {
                // A test session's queue news never reaches the brain (as with its alerts).
                let test_name = note.name.starts_with("qfix ") || note.name.starts_with("qfix-");
                if (test_name && !watch::test_daemon()) || (!note.session.is_empty() && crate::hc::get(&note.session).is_some_and(|t| watch::left_alone(&t))) {
                    eprintln!("[queue] (test session) {}", note.msg);
                    return;
                }
                tell.tell(note)
            }),
            watch: Box::new(move |session, text| {
                // Test sessions are never watched (nothing would ever report on them), and neither is a brain.
                if crate::hc::get(session).is_some_and(|t| watch::left_alone(&t) || brain::brain_of(&t).is_some()) {
                    return;
                }
                if let Err(e) = watch.add(session, text, None) {
                    eprintln!("[queue] couldn't watch {session}: {e:#}");
                }
            }),
            // A message between sessions: into its space's thread.
            peer: Box::new({
                let shared = shared.clone();
                move |e| shared.update(|s| crate::peers::push(&mut s.threads, e))
            }),
        });
    }
    sendq.start();
    {
        // A merge (the user's, or on GitHub one its session waited on): the session and the brain are told.
        let (sendq, watches, asks) = (sendq.clone(), watches.clone(), asks.clone());
        prs.on_merged(Box::new(move |pr, by| {
            // Its questions ("merge it, or leave it open?") are settled by the merge.
            asks.settled_by_merge(pr, by);
            // Its space, should it be a bug space whose fix is now all in dev: closed once nothing there works or waits.
            missions::merged(pr);
            after_merge(&sendq, &watches, pr, by)
        }));
        // Open PRs looked at gently; those the tower may merge itself (`[prs]
        // auto_merge_low_risk`, off unless the user turns it on) merged.
        let (prs, decisions, shared) = (prs.clone(), decisions.clone(), shared.clone());
        let merger = automerge::AutoMerger::new(prs.clone(), auto_merge_on).with_roots(crate::impact::roots).with_cards(decisions.clone());
        thread::Builder::new().name("prs".into()).spawn(move || {
            let mut was: Option<bool> = None;
            loop {
                for k in prs.due(crate::history::now_ms()) {
                    prs.poll(&k);
                }
                // The setting turned: in the state for the windows, and the queue as it is now.
                let on = merger.on();
                if was != Some(on) {
                    shared.update(|s| s.auto_merge = on);
                    if was.is_some() {
                        eprintln!("[automerge] {}", if on { "on: low-risk PRs into dev are merged by the tower" } else { "off" });
                        sync_merges(&decisions, &prs);
                    }
                    was = Some(on);
                }
                merger.tick();
                thread::sleep(Duration::from_secs(10));
            }
        })?;
    }
    // A reviewer for each PR a space's sessions open (where review is on), until both agree.
    let reviews = reviews::Reviews::open(
        prs.clone(),
        shared.clone(),
        std::sync::Arc::new(reviews::Real { sendq: sendq.clone(), decisions: decisions.clone(), watches: watches.clone() }),
    );
    reviews.start();
    // The files the user's word is kept in: tried again while one can't be read, and told on a card.
    {
        let (d, all) = (decisions.clone(), prs.clone());
        let known = std::sync::Arc::new(move || {
            sync_merges(&d, &all);
        });
        unread::start(unread::Files { ui: crate::config::ui_dir(), prs: prs.clone(), reviews: reviews.clone(), decisions: decisions.clone(), known });
    }
    // A push note to a reviewer says the PR's head as GitHub has it when it goes in (or nothing).
    {
        let r = reviews.clone();
        sendq.on_send(std::sync::Arc::new(move |key: &str, session: &str| r.fresh_push(key, session)));
    }
    // The agenda ledger: what the user asked for, followed until it's done.
    let agendas = agendas::Agendas::open();
    // A space's goal follows the user's requests there.
    goals::start();
    agendas.start(agendas::Ctx { sendq: sendq.clone(), watches: watches.clone(), asks: asks.clone(), shared: shared.clone(), decisions: decisions.clone() });
    // (All that is read at the start only is read by now.)
    for line in crate::kept::put_aside() {
        watches.raise("", &line);
    }
    // Claude sessions in one space are told who the others are, as they join.
    let introducer = introduce::Introducer::new(sendq.clone());
    introducer.start();
    // Each space as a mission: quiet when its sessions are gone, ready when its work is done.
    let missions = {
        let watches = watches.clone();
        missions::Missions::new(shared.clone(), decisions.clone(), agendas.clone(), move |note| watches.tell_agenda(note))
    };
    missions.start();
    // What a restart of the Mac or Herdr closes, kept with the missions' looks and offered back.
    reopen::Reopen::open(decisions.clone()).start();
    // Herdr's window, checked every minute: hung while Herdr runs, the user is told on one card.
    herdr::start(decisions.clone());
    // The disk the tower's state lies on: its towers hear of it when it gets tight, the user when it is almost full.
    disk::start(decisions.clone());
    // Claude Code updates: what of each may touch what the tower reads, on one card per version.
    claude_code::start(decisions.clone());
    // And the sessions that wait for a restart on one: restarted while they are idle, ultracode on again.
    restart::start(decisions.clone(), asks.clone(), sendq.clone());
    // A session or a tower at its Claude account's usage limit, moved to the next account with usage.
    let failover = failover::Failover::open(decisions.clone(), sendq.clone());
    failover.start();
    // Each account's usage, and who the failover moved: in the state, for the windows and the phone.
    failover.publish_to(shared.clone());
    // Each account's MCP servers, read again every few minutes; the brains' instructions follow a change.
    crate::mcps::keep_fresh(|_| {
        if let Err(e) = crate::brain::write_prompt() {
            eprintln!("[mcps] the brains' instructions weren't written again: {e:#}");
        }
    });
    // Jobs sessions leave running in the background (a training run while
    // the session waits on it): seen, shown, and told when they end or go quiet.
    let running = {
        let watches = watches.clone();
        running::Running::open(shared.clone(), std::sync::Arc::new(move |note| watches.tell_agenda(note)))
    };
    running.start();
    // "Merge all N": a merge card's PRs, merged in order by the tower.
    merges::Merges::new(shared.clone(), prs.clone(), sendq.clone(), decisions.clone()).start();
    // What each PR in the merge queue does, in words (its description summarized); one without asks its session for one.
    describe::start(prs.clone(), sendq.clone());
    // What each question in front of the user is about, in a sentence or two.
    gist::start(decisions.clone());
    // A YouTrack ticket for each PR sessions open in the owners' repos (`[youtrack]`, off unless turned on).
    youtrack::start(prs.clone());
    // A PR in the user's merge queue that conflicts with its base (or fell behind it): its session fixes it first.
    fixes::start(prs.clone(), std::sync::Arc::new(fixes::Real { sendq: sendq.clone(), gh: prs.gh().to_path_buf(), decisions: decisions.clone() }));
    // What the tower opened for the user lately, to show with the reply and to undo.
    let acts = acts::Acts::open(shared.clone(), hub.clone());
    // Where each space's changes stand: open, on dev, on prod (from GitHub, never from what sessions say).
    releases::Releases::new(prs.clone(), shared.clone(), prs.gh().to_path_buf(), Some(releases::cache_path())).start();
    // A space's plan before it is launched, and its planner (`tower plan`).
    let plans = {
        // A stage sees its PRs' checks; the plan's questions go to the brain or the user's queue.
        let store = prs.clone();
        let pr_checks: plans::PrChecks = std::sync::Arc::new(move |key: &str| store.get(key).and_then(|p| p.validation));
        let brain: plans::BrainNote = std::sync::Arc::new(|text: &str| {
            brains::note_about(text, false).inspect_err(|e| eprintln!("[plans] the brain can't take it: {e:#}")).is_ok()
        });
        // A draft is read by a critic before its questions go out; each stage shows its agenda tasks.
        let critic: plans::CriticCall = std::sync::Arc::new(|prompt: &str| crate::covered::ask(prompt));
        let ledger = agendas.clone();
        let stage_tasks: plans::StageTasks = std::sync::Arc::new(move |plan: &str| {
            let want = format!("{plan}/");
            ledger
                .ledger()
                .agendas
                .iter()
                .flat_map(|a| a.tasks.iter())
                .filter_map(|t| {
                    let st = t.stage.strip_prefix(&want)?;
                    Some((st.to_string(), serde_json::json!({ "id": t.id, "title": t.title, "state": t.state, "session": t.session, "name": t.name })))
                })
                .collect()
        });
        // A revision's checks reach the PRs that opened already (each keeps what it reported).
        let store = prs.clone();
        let planned_checks: plans::PlannedChecks = std::sync::Arc::new(move |key: &str, planned: &str, v| drop(store.follow_plan(key, planned, v)));
        // A PR found before the planner predicted it takes the prediction a revision names it in.
        let (store, linker) = (prs.clone(), prs.clone());
        let door = plans::PrDoor {
            unmatched: std::sync::Arc::new(move |space: &str| unmatched_of(&store.list(), space)),
            link: std::sync::Arc::new(move |key: &str, planned: &str, v| drop(linker.set_planned(key, Some(planned.to_string()), Some(v)))),
        };
        plans::Plans::open(shared.clone(), sendq.clone()).wired(decisions.clone(), pr_checks, brain).reviewed(critic, stage_tasks).giving_checks(planned_checks).linking(door)
    };
    plans.start();
    plans.give_all_checks();
    // A PR found from now on carries its review score: its plan's prediction, and its own files.
    {
        let (plans, gh) = (plans.clone(), prs.gh().to_path_buf());
        prs.on_score(Box::new(move |pr| score_found(&plans, &gh, pr, &crate::impact::roots())));
        // A PR's session is the one that opened it, never one that only mentions it; those the
        // tower took for another's are moved to it (in the background: every transcript is read once).
        let owners = std::sync::Arc::new(owners::Owners::default());
        let o = owners.clone();
        prs.on_owner(Box::new(move |pr, mentions, only_it| o.opener(pr, mentions, only_it)));
        let p = prs.clone();
        let _ = std::thread::Builder::new().name("pr-owners".into()).spawn(move || {
            let moved = p.reown(&owners.everyone());
            eprintln!("[prs] owners checked: {} moved to the session that opened them", moved.len());
            // Then every minute: PRs sessions opened that no turn's end showed (GitHub's API, a pushed branch).
            let mut sweep = owners::Sweep::default();
            loop {
                thread::sleep(owners::SWEEP_EVERY);
                sweep.run(&owners, &p);
            }
        });
        // A session that finished its turn on a PR without reporting its planned checks: told once, quietly.
        let sendq = sendq.clone();
        prs.on_unreported(Box::new(move |pr, missing| {
            if pr.session.is_empty() {
                return false;
            }
            let tower = crate::config::tower_bin().display().to_string();
            // None missing: a PR no plan predicted, with no validation reported (only while auto-merge can use it).
            let note = if missing.is_empty() {
                if !crate::config::Config::live().prs.auto_merge_low_risk {
                    return false;
                }
                crate::prscore::unvalidated_note(pr, &tower)
            } else {
                crate::prscore::unreported_note(pr, missing, &tower)
            };
            if let Err(e) = sendq.add_note(&pr.session, &note) {
                eprintln!("[prs] {}: couldn't tell {} about its unreported checks: {e:#}", pr.key(), pr.session);
                return false;
            }
            true
        }));
    }
    let daemon = Daemon { cfg, shared, mouth, narrator, ears, watches, lan, asks, sendq, prs, agendas, introducer, decisions, missions, brains, acts, plans, reviews, failover, running };
    // The phone API reaches the rest of the tower through the daemon itself
    // (`desk`), so it starts only now that the daemon is whole.
    daemon.lan.attach(std::sync::Arc::new(daemon.clone()));
    if daemon.cfg.lan.enabled
        && let Err(e) = daemon.lan.start(&daemon.cfg.lan)
    {
        eprintln!("[phone] the phone API didn't start: {e:#}");
    }
    for conn in listener.incoming() {
        let Ok(conn) = conn else { continue };
        let d = daemon.clone();
        thread::spawn(move || {
            if let Err(e) = d.serve(conn) {
                eprintln!("[socket] {e:#}");
            }
        });
    }
    Ok(())
}

impl Daemon {
    /// A session took a prompt (its hook said so). Whose it is: the tower's
    /// own (it typed it: the queue, a reply, the task the session was started
    /// with), another terminal's (`hc send` from a brain or a session), or the
    /// user's, typed in the session's own terminal (`typed`). The user's
    /// answers the question that session asked at the end of its turn, if
    /// one is open (and a reply the tower held for it is not sent, when the
    /// words answer the same): written down as a `request` with status
    /// `answer`, no agenda; else it is new work: their request in that session, in the record (a
    /// `request` from `terminal:<address>`, in its space, never a chat
    /// message) and an agenda of its own (origin `terminal`). Nothing of it
    /// is said, and no brain is told.
    fn prompted(&self, ev: &sessions::AgentEvent, t: Option<&serde_json::Value>) {
        let Some(t) = t else { return };
        // A test session (the tower's own fixtures), or a brain: not the user's work.
        if watch::left_alone(t) || brain::brain_of(t).is_some() {
            return;
        }
        let given = typed::given_task(t);
        let whose = typed::whose(&ev.terminal, &ev.text, given.as_deref(), ev.at_ms);
        // What it asks at the end of this turn is whose word it works on.
        match whose.order(brains::name_at) {
            typed::Order::User => sessions::registry().given(&ev.terminal, None, crate::hc::turn(t)),
            typed::Order::Tower(tower) => sessions::registry().given(&ev.terminal, Some(&tower), crate::hc::turn(t)),
            typed::Order::Same => {}
        }
        if whose != typed::Whose::User {
            // The words of an answer that never arrived, its card open again: the user gives it there themselves (or it came late).
            if self.asks.said_there(&whose, &ev.terminal, &ev.text, crate::hc::turn(t), ev.at_ms) {
                return;
            }
            eprintln!("[terminal] {}: a prompt from {whose:?}, not the user's", ev.terminal);
            self.asks.typed_by_tower(&ev.terminal, crate::hc::turn(t));
            return;
        }
        let (d, ev, t) = (self.clone(), ev.clone(), t.clone());
        thread::spawn(move || d.typed_there(&ev, &t));
    }

    /// The brain `brain` handed `session` an instruction: when the user spoke
    /// to that brain since the session asked them something at the end of
    /// its turn, the instruction may be their answer, relayed (`Asks::relayed`,
    /// in a thread: it asks the model). Its card closes then.
    fn relayed(&self, brain: &str, session: &str, text: &str) {
        let Some((at_ms, words)) = brain::last_asked(brain) else { return };
        if !self.asks.list().iter().any(|s| s.session == session && s.kind == "text" && s.at_ms <= at_ms) {
            return;
        }
        let (asks, session, text) = (self.asks.clone(), session.to_string(), text.to_string());
        thread::spawn(move || {
            for id in asks.relayed(&session, &words, at_ms, &text) {
                eprintln!("[questions] {id} ({session}): the user's answer, passed on by the tower: settled");
            }
        });
    }

    /// The brain `brain` handed `session` an instruction (`text`): it may
    /// answer what the session asked at the end of a turn of that tower's
    /// (`Asks::told_by_tower`, in a thread: it asks the model).
    fn answered_by_tower(&self, brain: &str, session: &str, text: &str) {
        if !self.asks.list().iter().any(|s| s.session == session && s.asks_tower == brain) {
            return;
        }
        let (asks, brain, session, text) = (self.asks.clone(), brain.to_string(), session.to_string(), text.to_string());
        thread::spawn(move || asks.told_by_tower(&brain, &session, &text));
    }

    /// A session's turn ended with `said`. When what started that turn was
    /// a message of the user's (typed in its terminal, or their answer on
    /// its card) or one the tower queued for it, its reply is kept as one
    /// (`reply`, `reply_to` naming that message: `history::message_for_turn`),
    /// once, so the conversation pairs them. Not for the tower's own
    /// terminals or a test session.
    /// The conversation of the session at `from` goes on at `to` (`t`: its
    /// terminal now): resumed in another space's tab, or put back after a
    /// restart. It is the same session: its open PRs, the reviews of them
    /// and its decisions are `to`'s, and none of them ends for `from`
    /// having gone. Not while `from` still runs (two terminals on one
    /// conversation: which one is it is not known, so nothing moves).
    /// `origin`: the conversation `to`'s is a copy of, if it is one (`AgentEvent::forked_from`).
    fn carry_over(&self, from: &str, to: &str, t: Option<&serde_json::Value>, origin: &str) {
        if from == to || crate::hc::get(from).is_some_and(|f| f["state"] == "live") {
            return;
        }
        let name = t.map(crate::hc::spoken_name).unwrap_or_default();
        let space = t.and_then(crate::spaces::space_of);
        let prs = self.prs.carry_over(from, to, &name, space.as_deref());
        let reviews = self.reviews.carry_over(from, to, t.and_then(crate::hc::created_ms));
        self.decisions.carry_over(from, to, space.as_deref());
        // What waits for it goes with it (a notice about one of those PRs, too).
        self.sendq.follow(from, to);
        sessions::registry().moved(from, to, origin);
        eprintln!(
            "[sessions] {to} goes on with {from}'s conversation: {} PR(s) and {} review(s) are its now{}",
            prs.len(),
            reviews.len(),
            if prs.is_empty() { String::new() } else { format!(" ({})", prs.join(", ")) }
        );
    }

    fn replied(&self, address: &str, t: Option<&serde_json::Value>, said: &str) {
        let Some(t) = t else { return };
        if said.trim().is_empty() || watch::left_alone(t) || brain::brain_of(t).is_some() {
            return;
        }
        let Some(s) = sessions::registry().get(address).filter(|s| !s.prompt.trim().is_empty() && s.prompt_ms > 0) else { return };
        let (address, said, name, space) = (address.to_string(), said.trim().to_string(), crate::hc::spoken_name(t), crate::spaces::space_of(t));
        crate::history::later(move || {
            let entries = crate::history::load_tail(1 << 20);
            let Some(at) = crate::history::message_for_turn(&entries, &address, &s.prompt, s.prompt_ms) else { return };
            if entries.iter().any(|e| e.kind == "reply" && e.session.as_deref() == Some(address.as_str()) && e.reply_to == Some(at)) {
                return;
            }
            eprintln!("[sessions] {address} ({name}) answered the message of {at}");
            crate::history::append(crate::history::Entry {
                kind: "reply".into(),
                session: Some(address),
                name: Some(name).filter(|n| !n.is_empty()),
                space,
                text: said,
                reply_to: Some(at),
                ..Default::default()
            });
        });
    }

    /// The tower as the relay (`crate::relay`): the `To <address>: …` lines
    /// of a session's final message go to those sessions of its space, and
    /// the answer to a question another session sent it goes back to that
    /// session when it wrote it nothing itself. Off the hook's thread.
    fn relay_turn(&self, address: &str, t: Option<&serde_json::Value>, said: &str) {
        let Some(t) = t.filter(|t| !watch::left_alone(t) && brain::brain_of(t).is_none()) else { return };
        let Some(me) = crate::peers::sender_of(t) else { return };
        if said.trim().is_empty() {
            return;
        }
        let turn = sessions::registry().get(address).filter(|s| s.prompt_ms > 0).map(|s| (s.prompt.clone(), s.prompt_ms));
        let (d, address, said) = (self.clone(), address.to_string(), said.to_string());
        thread::spawn(move || {
            let mut sent_to: Vec<String> = vec![];
            for (who, msg) in crate::relay::to_lines(&said) {
                let Some(to) = relay_target(me.space.as_deref(), &who, &address) else { continue };
                let r = d.queue("add", &to, &msg, None, &[], None, Some(&address));
                eprintln!("[relay] {address} ({}) → {to}: \"{}\" {}", me.name, crate::agenda::clip(&msg, 80), if r.ok { "queued" } else { r.error.as_deref().unwrap_or("refused") });
                if r.ok {
                    sent_to.push(to);
                }
            }
            let Some((prompt, since)) = turn else { return };
            let Some((asker, _, _)) = crate::relay::started_by(&prompt) else { return };
            let wrote_back = sent_to.contains(&asker)
                || d.sendq.wrote_to_since(&address, &asker, since)
                || crate::history::load_tail(1 << 20).iter().any(|e| e.kind == "peer" && e.at >= since && e.from.as_deref() == Some(address.as_str()) && e.session.as_deref() == Some(asker.as_str()));
            if let Some((to, text)) = crate::relay::answer_back(&prompt, &said, wrote_back) {
                let r = d.queue("add", &to, &text, None, &[], None, Some(&address));
                eprintln!("[relay] {address} ({}) answered {to} at its turn's end: {}", me.name, if r.ok { "carried back" } else { r.error.as_deref().unwrap_or("refused") });
            }
        });
    }

    /// What the user typed in a session's own terminal (`prompted`).
    fn typed_there(&self, ev: &sessions::AgentEvent, t: &serde_json::Value) {
        let address = ev.terminal.as_str();
        let words = crate::introduce::task_from_prompt(&ev.text).unwrap_or_else(|| ev.text.trim().to_string());
        let (name, space) = (crate::hc::spoken_name(t), crate::spaces::space_of(t));
        eprintln!("[terminal] {address} ({name}): the user typed in its terminal: {}", crate::agenda::clip(&words, 120));
        // What the tower has waiting for it may say what the user just did: checked before it goes.
        self.sendq.user_said(address, &words, ev.at_ms);
        brain::told(address, &words, ev.at_ms);
        // A card a brain raised that it waits on may be settled by these words ("i labeled all").
        self.decisions.typed_in(address, &name, &self.asks.asks_now(address), &words);
        // "Don't deploy dev until I've merged the rest": the tower's own yes to dev deploys waits too.
        self.asks.heard_on_deploys(space.as_deref(), &words, &[], false);
        if self.asks.typed_there(address, &words, ev.at_ms) {
            // An answer to its question, not new work: no agenda, but what the
            // user said there is written down (their conversation with it shows it).
            let entry = crate::history::Entry {
                kind: "request".into(),
                status: Some("answer".into()),
                text: words,
                source: Some(format!("terminal:{address}")),
                session: Some(address.to_string()),
                name: Some(name).filter(|n| !n.is_empty()),
                space,
                record: true,
                ..Default::default()
            };
            crate::history::later(move || crate::history::append(entry));
            return;
        }
        let r = self.agendas.typed(crate::agenda::Typed {
            session: address.to_string(),
            name: name.clone(),
            created_ms: crate::hc::created_ms(t),
            space: space.clone(),
            words: words.clone(),
            at_ms: ev.at_ms,
        });
        let entry = crate::history::Entry {
            kind: "request".into(),
            text: words,
            source: Some(format!("terminal:{address}")),
            session: Some(address.to_string()),
            name: Some(name).filter(|n| !n.is_empty()),
            space,
            agenda: Some(r.agenda),
            record: true,
            ..Default::default()
        };
        crate::history::later(move || crate::history::append(entry));
    }
}

/// A PR its session made was merged (`by`: mac, phone:<device>, github):
/// the session is queued that it was, so it can carry on, and the brain is
/// told (as a report on work it handed out: through the focus).
/// `tower validate`: a planned check of a PR, reported by its session (or
/// the PR's checks, with no check named). The PR is its key, its link, or
/// `#12` (the caller's own); one the tower doesn't know yet is looked up on
/// GitHub now as the caller's, as its turn's end would.
fn validate(prs: &crate::prs::Prs, pr: &str, check: &str, status: &str, evidence: &str, from: Option<&str>) -> anyhow::Result<serde_json::Value> {
    let key = pr_key(prs, pr, from)?;
    let pr = if check.trim().is_empty() {
        prs.get(&key).ok_or_else(|| anyhow::anyhow!("no PR {key}"))?
    } else {
        let p = prs.report_check(&key, check, status, evidence, from.unwrap_or(""))?;
        eprintln!("[prs] {key}: check {check} {status} (by {})", from.unwrap_or("?"));
        // A session reports after it pushed: GitHub is asked for its head now, not at the next poll,
        // so a review under way follows it at once (the "update" moves it).
        let (store, k) = (prs.clone(), key.clone());
        let _ = std::thread::Builder::new().name("validate-poll".into()).spawn(move || drop(store.poll(&k)));
        p
    };
    Ok(serde_json::json!({ "pr": pr.key(), "planned": pr.score.as_ref().and_then(|s| s.planned.clone()), "validation": pr.validation, "line": pr.validation.as_ref().map(|v| v.line()) }))
}

/// The PRs of `space` that took no prediction when they were found, open
/// or merged (closed unmerged ones were no one's), for a late link
/// (`crate::plans::Book::late_link`). Not one still being scored: it is matched as it is found.
fn unmatched_of(prs: &[crate::prs::Pr], space: &str) -> Vec<crate::plans::Unmatched> {
    prs.iter()
        .filter(|p| p.space.as_deref().is_some_and(|s| s.trim().eq_ignore_ascii_case(space.trim())))
        .filter(|p| p.open() || p.state == "merged")
        .filter(|p| p.score.as_ref().is_some_and(|s| s.planned.is_none()))
        .map(|p| crate::plans::Unmatched { key: p.key(), space: space.to_string(), repo: p.repo.clone(), base: p.base.clone(), title: p.title.clone() })
        .collect()
}

/// `tower plan remap <id> <n> <pr>`: the plan's predicted PR `n` is that
/// real PR, which takes its planned checks (results it had for them stay);
/// the PR it was matched to before loses them: no plan predicted that one.
fn remap_plan_pr(plans: &plans::Plans, prs: &crate::prs::Prs, id: &str, body: Option<&serde_json::Value>) -> anyhow::Result<serde_json::Value> {
    let b = body.cloned().unwrap_or_default();
    let n = b["n"].as_u64().ok_or_else(|| anyhow::anyhow!("tower plan remap <id> <n> <pr>"))? as u32;
    // `none`: the prediction is no PR's; the one that took it loses its planned checks.
    if b["pr"].as_str().is_some_and(|w| w.trim().eq_ignore_ascii_case("none")) {
        let id = if id.trim().is_empty() { anyhow::bail!("tower plan remap <id> <n> none: give the plan") } else { id.trim() };
        let was = plans.unmap(id, n)?;
        if let Some(old) = &was {
            prs.set_planned(old, None, None);
        }
        eprintln!("[plans] {id}: PR {n} is no PR's now{}", was.as_ref().map(|w| format!(" (it was {w})")).unwrap_or_default());
        return Ok(serde_json::json!({ "plan": id, "n": n, "pr": null, "was": was }));
    }
    // From a session (`tower validate <pr> --predicted <plan>:<n>`): its own `#12`, and only a prediction no other PR has.
    let key = pr_key(prs, b["pr"].as_str().unwrap_or(""), b["from"].as_str())?;
    let pr = prs.get(&key).ok_or_else(|| anyhow::anyhow!("the tower doesn't know {key} yet"))?;
    let id = if id.trim().is_empty() { anyhow::bail!("tower plan remap <id> <n> <pr>: give the plan") } else { id.trim() };
    let had = pr.score.as_ref().and_then(|s| s.planned.clone());
    let (p, was) = plans.remap(id, n, &key, b["free_only"].as_bool().unwrap_or(false))?;
    if !p.base.trim().is_empty() && !p.base.eq_ignore_ascii_case(&pr.base) {
        eprintln!("[plans] {id}: PR {n} predicted into {}, {key} is into {}", p.base, pr.base);
    }
    if let Some(old) = &was {
        prs.set_planned(old, None, None);
    }
    let now = prs.set_planned(&key, Some(format!("{id}#{n}")), Some(p.validation())).ok_or_else(|| anyhow::anyhow!("{key} went meanwhile"))?;
    eprintln!("[plans] {id}: PR {n} is {key} now{}{}", was.as_ref().map(|w| format!(", not {w}")).unwrap_or_default(), had.as_ref().map(|h| format!(" (it was {h})")).unwrap_or_default());
    Ok(serde_json::json!({ "plan": id, "n": n, "pr": key, "was": was, "had": had, "title": p.title, "validation": now.validation, "line": now.validation.as_ref().map(|v| v.line()) }))
}

/// `tower impact` as asked: a PR whose record older rules made is read
/// again first (open or not), so what it says is by the rules the search has now.
fn impact_request(prs: &crate::prs::Prs, pr: &str, verdict: &str, text: &str, from: Option<&str>, roots: &dyn Fn() -> Vec<std::path::PathBuf>) -> anyhow::Result<serde_json::Value> {
    let key = pr_key(prs, pr, from)?;
    if let Some(p) = prs.get(&key).filter(|p| p.impact.as_ref().is_some_and(|i| i.rules < crate::impact::RULES)) {
        if automerge::read_again(prs, &p, &roots()).is_some() {
            eprintln!("[prs] {key}: read again by the search's newer rules, as asked");
        }
    }
    impact_report(prs, &key, verdict, text, from)
}

/// `tower impact`: who depends on a PR's changes (with no verdict), or a
/// break found, or none, by compiling, type-checking or running the dependents' tests.
fn impact_report(prs: &crate::prs::Prs, pr: &str, verdict: &str, text: &str, from: Option<&str>) -> anyhow::Result<serde_json::Value> {
    let key = pr_key(prs, pr, from)?;
    let pr = if verdict.trim().is_empty() {
        prs.get(&key).ok_or_else(|| anyhow::anyhow!("no PR {key}"))?
    } else {
        let p = prs.report_impact(&key, verdict, text, from.unwrap_or(""))?;
        eprintln!("[prs] {key}: impact {verdict} (by {}): {text}", from.unwrap_or("?"));
        p
    };
    Ok(serde_json::json!({
        "pr": pr.key(),
        "impact": pr.impact,
        "line": pr.impact.as_ref().map(|i| i.line()),
        "breaks": pr.impact.as_ref().is_some_and(|i| i.breaks()),
        // Why a clean check given doesn't clear it (none: it does, or none was given).
        "uncleared": pr.impact.as_ref().and_then(|i| i.uncleared(&pr.head_sha)),
        "head": pr.head_sha,
    }))
}

/// `tower pr hold` and `tower pr unhold` of `pr`: the merge the user doesn't want yet, or wants after all. Let go, it goes
/// its way as if it had never been held (`line`: which way that is).
fn hold_pr(decisions: &decisions::Decisions, prs: &crate::prs::Prs, pr: &crate::prs::Pr, words: &str, unhold: bool, by: &str, on: bool) -> Result<serde_json::Value, decisions::Refused> {
    let (k, not) = (pr.key(), if unhold { "Not let go from hold" } else { "Not put on hold" });
    if !pr.open() {
        return Err(decisions::Refused::TooLate(format!("{not}: {}.", crate::decisions::ended_before(pr))));
    }
    if !unhold {
        return decisions.hold_pr(pr, words, by);
    }
    if pr.held_ms.is_none() && !decisions.holds_merge(pr) {
        return Err(decisions::Refused::Bad(format!("{not}: the merge of PR #{} isn't on hold.", pr.number)));
    }
    decisions.unhold_pr(&k);
    prs.let_go(&k, crate::history::now_ms());
    let line = prs.get(&k).and_then(|p| crate::prscore::auto_line(&p, on)).unwrap_or_else(|| "Yours to merge.".into());
    Ok(serde_json::json!({ "pr": k, "line": line }))
}

/// Where a PR's name comes from that somebody typed: the terminal, its space, and the repo it runs in.
struct NamedFrom<'a> {
    from: Option<&'a str>,
    space: Option<&'a str>,
    here: &'a dyn Fn() -> Option<String>,
}

/// `tower pr hold` (`tower pr unhold`) of the PR that `name` means, wherever it stands. More than one that fits are all
/// held, and named; let go is only one that is clear. `may`: whether whoever asks may do that to this one (Err: why not).
/// What became of each (`prs`), and what there is to say of it; Err as well: those that weren't, and why.
#[allow(clippy::too_many_arguments)]
fn hold_named(decisions: &decisions::Decisions, prs: &crate::prs::Prs, name: &str, typed: &NamedFrom, words: &str, unhold: bool, by: &str, on: bool, may: &dyn Fn(&str) -> Result<(), String>) -> Response {
    let not = if unhold { "Not let go from hold" } else { "Not put on hold" };
    let mut fits = match named::find(prs, name, typed.from, typed.space, typed.here) {
        Ok(l) => l,
        Err(e) => return Response::err(format!("{not}: {e}.")),
    };
    if unhold {
        let held = |t: &named::Target| match prs.get(&t.key()) {
            Some(p) => p.held_ms.is_some() || decisions.holds_merge(&p),
            None => decisions.ahead(&t.key()).is_some(),
        };
        let on_hold: Vec<named::Target> = fits.iter().filter(|t| held(t)).cloned().collect();
        let keys: Vec<String> = on_hold.iter().map(named::Target::key).collect();
        // (One PR in two spellings is one.)
        if keys.iter().any(|k| !k.eq_ignore_ascii_case(&keys[0])) {
            return Response::err(format!("{not}: \"{}\" may be {}, and each of them is on hold. Say which one they mean, by its key.", name.trim(), keys.join(" or ")));
        }
        match (on_hold.is_empty(), &fits[..]) {
            (true, [named::Target::Ahead(..)]) => return Response::err(format!("{not}: the tower doesn't know {} yet, and nobody put it on hold.", fits[0].key())),
            (true, [_, _, ..]) => return Response::err(format!("{not}: \"{}\" may be {}, and none of them is on hold.", name.trim(), fits.iter().map(named::Target::key).collect::<Vec<_>>().join(" or "))),
            (true, _) => {}
            (false, _) => fits = on_hold,
        }
    }
    let (mut done, mut refused) = (vec![], vec![]);
    for t in &fits {
        let k = t.key();
        match may(&k).and_then(|()| hold_one(decisions, prs, t, words, unhold, by, on).map_err(|e| e.to_string())) {
            Ok(mut v) => {
                v["pr"] = k.into();
                done.push(v);
            }
            Err(e) => refused.push(if fits.len() > 1 { format!("{k}: {e}") } else { e }),
        }
    }
    let several = (!unhold && done.len() > 1).then(|| {
        let keys: Vec<&str> = done.iter().filter_map(|v| v["pr"].as_str()).collect();
        format!("\"{}\" may be {}: each of them is on hold until they say which one they mean.", name.trim(), keys.join(" or "))
    });
    Response { ok: refused.is_empty(), error: Some(refused.join("\n")).filter(|e| !e.is_empty()), state: Some(serde_json::json!({ "prs": done, "several": several })) }
}

fn hold_one(decisions: &decisions::Decisions, prs: &crate::prs::Prs, t: &named::Target, words: &str, unhold: bool, by: &str, on: bool) -> Result<serde_json::Value, decisions::Refused> {
    let k = t.key();
    if !unhold && prs.get(&k).is_none() {
        let v = decisions.hold_ahead(&k, words, by);
        // (It came while that was written down: it has its card at once.)
        if prs.get(&k).is_some() {
            sync_merges_as(decisions, prs, on);
        }
        return Ok(v);
    }
    match prs.get(&k) {
        Some(pr) => hold_pr(decisions, prs, &pr, words, unhold, by, on),
        None => {
            decisions.unhold_pr(&k);
            Ok(serde_json::json!({ "line": "The tower doesn't know it yet: once it does, it goes its way like any other." }))
        }
    }
}

/// A PR as a session names it (its key, its link, or `#12`: the caller's
/// own), as its key; one the tower doesn't know yet is looked up on GitHub
/// now as the caller's, as its turn's end would.
fn pr_key(prs: &crate::prs::Prs, pr: &str, from: Option<&str>) -> anyhow::Result<String> {
    if let Some(e) = prs.unread() {
        anyhow::bail!("the tower's file of its PRs can't be read ({e}): say it again once it can");
    }
    let Some((repo, n)) = crate::reviews::pr_of(pr) else { anyhow::bail!("give the PR: its key (owner/repo#12), its link, or #12") };
    let key = match repo {
        Some(r) => prs.key_of(&r, n),
        None => prs
            .list()
            .into_iter()
            .filter(|p| p.number == n && p.open())
            .min_by_key(|p| from.is_none_or(|f| p.session != f))
            .map(|p| p.key())
            .ok_or_else(|| anyhow::anyhow!("no open PR #{n} the tower knows: give its key (owner/repo#{n}) or its link"))?,
    };
    if prs.get(&key).is_none() {
        if let Some(why) = prs.shut() {
            anyhow::bail!("the tower takes in no new PR now, {key} neither: {why}. Say it again once it does");
        }
        let caller = from.ok_or_else(|| anyhow::anyhow!("the tower doesn't know {key} yet: run this from the session that opened it"))?;
        let t = crate::hc::get(caller).unwrap_or_default();
        let (name, space) = (crate::hc::spoken_name(&t), crate::spaces::space_of(&t));
        let repo = key.rsplit_once('#').map(|(r, _)| r.to_string()).unwrap_or_default();
        if prs.found(&[(repo, n)], caller, &name, space.as_deref(), false).is_empty() {
            anyhow::bail!("{key} isn't an open PR GitHub knows");
        }
    }
    Ok(key)
}

/// A PR's review as `tower pr track` says it: (status, reviewer, its last word).
type ReviewOf<'a> = dyn Fn(&crate::prs::Pr) -> Option<(String, String, String)> + 'a;

/// `tower pr track <pr> [--session <address>] [--space <space>]`: a PR the
/// tower didn't see opened (GitHub's API, a web page) becomes `session`'s
/// (the caller's when none is given), in `space` (else the session's own),
/// as at its turn's end (`Prs::track`). `#12` is in the session's repo.
/// `terminal`: a session's terminal as Herdr has it; `review`: the PR's
/// review (begun when it has none yet), as (status, reviewer, its last word).
fn track_request(
    prs: &crate::prs::Prs,
    pr: &str,
    session: Option<&str>,
    space: Option<&str>,
    from: Option<&str>,
    terminal: &dyn Fn(&str) -> Option<serde_json::Value>,
    review: &ReviewOf<'_>,
) -> anyhow::Result<serde_json::Value> {
    let Some(session) = session.or(from).map(str::trim).filter(|s| !s.is_empty()) else {
        anyhow::bail!("say whose it is: tower pr track {pr} --session <the address of the session that opened it>")
    };
    let t = terminal(session).ok_or_else(|| anyhow::anyhow!("no session {session} here"))?;
    let name = crate::hc::spoken_name(&t);
    let space = space.map(str::trim).filter(|s| !s.is_empty()).map(String::from).or_else(|| crate::spaces::space_of(&t));
    let Some(space) = space else { anyhow::bail!("{session} is in no space: say which (--space <space>)") };
    let (repo, n) = match crate::reviews::pr_of(pr) {
        Some((Some(repo), n)) => (repo, n),
        Some((None, n)) => {
            let repo = reviews::repo_of_terminal(&t).and_then(|d| crate::prs::repo_at(&d));
            (repo.ok_or_else(|| anyhow::anyhow!("{session}'s folder has no GitHub origin: give the PR's key (owner/repo#{n})"))?, n)
        }
        None => anyhow::bail!("give the PR: its key (owner/repo#12), its link, or #12"),
    };
    let (p, how) = prs.track(&repo, n, session, &name, Some(&space))?;
    let r = review(&p);
    let whose = format!("{} ({session})'s, in {space}", if p.name.is_empty() { session } else { &p.name });
    let mut line = match how {
        "tracked" => format!("tracked as {whose}"),
        "recorded" => format!("merged already, so kept as {whose} for its release track only"),
        "moved" => format!("moved: now {whose}"),
        _ => format!("tracked already as {whose}"),
    };
    line.push_str(&match &r {
        Some((status, reviewer, _)) if status == "reviewing" && reviewer.is_empty() => "; its reviewer is opening".to_string(),
        Some((status, reviewer, _)) if !reviewer.is_empty() => format!("; its review: {status} ({reviewer})"),
        Some((status, _, _)) => format!("; its review: {status}"),
        None if !p.open() => format!("; no review: it is {}", p.state),
        None => "; no review (its space has review off)".to_string(),
    });
    line.push_str(if p.waiting { "; its merge card follows once it is reviewed" } else { "" });
    Ok(serde_json::json!({
        "pr": p.key(),
        "how": how,
        "session": p.session,
        "name": p.name,
        "space": p.space,
        "waiting": p.waiting,
        "review": r.map(|(status, reviewer, line)| serde_json::json!({ "status": status, "reviewer": reviewer, "line": line })),
        "line": line,
    }))
}

/// `[prs] auto_merge_low_risk` as config.toml has it now.
fn auto_merge_on() -> bool {
    crate::config::Config::live().prs.auto_merge_low_risk
}

/// The PRs that wait for the user's merge, as decisions: those the tower
/// is on its way to merging itself (auto-merge on) wait for nobody.
fn sync_merges(decisions: &decisions::Decisions, prs: &crate::prs::Prs) {
    sync_merges_as(decisions, prs, auto_merge_on());
}

/// `sync_merges`, with the tower's own merges `on` or off.
fn sync_merges_as(decisions: &decisions::Decisions, prs: &crate::prs::Prs, on: bool) {
    // (While the PRs aren't known, their cards stay as they are: none known isn't none open.)
    if prs.unread().is_some() {
        return;
    }
    if decisions.holds_lost() {
        if !decisions.holds_marked() {
            prs.holds_unknown(crate::history::now_ms());
        }
        decisions.mark_holds(prs.saved());
    }
    let owed = decisions.marks_owed();
    for (k, m) in &owed {
        prs.hold_as(std::slice::from_ref(k), m.since_ms, m.wiped);
    }
    if prs.saved() {
        decisions.marks_kept(&owed);
    }
    // (What they held before the PR was here has the first word: no card of it comes up in front of them.)
    decisions.turned_up(&prs.list());
    // (Before what is asked there goes into the merge card its PR gets now.)
    for (keys, since) in decisions.held_among(&prs.list()) {
        prs.hold_merging(&keys, since);
    }
    decisions.sync_prs(&crate::prscore::for_the_user(&prs.list(), on));
    // What a card on hold has is held, those too that weren't known when it was put there, or that an older tower's card has.
    for (keys, since) in decisions.held_merges() {
        prs.hold_merging(&keys, since);
        if !prs.saved() {
            decisions.owe_marks(&keys, since, false);
        }
    }
}

/// A PR's review score when it is found: the prediction it is in the plan
/// its space was launched with (none: no plan predicted it), and its own
/// title and the files merging it changes (GitHub asked). When GitHub can't say, the
/// prediction alone, to be read again before any merge. With it, the
/// validation the plan gives it (its checks, none reported yet, and its edge cases).
/// And who outside depends on what it changes (`crate::impact`: its diff,
/// and every checkout under `roots`), which makes it a breaking change
/// when anything uses what it removes or changes.
fn score_found(plans: &plans::Plans, gh: &std::path::Path, pr: &crate::prs::Pr, roots: &[std::path::PathBuf]) -> crate::prscore::Scored {
    let (files, names, sha, impact) = match crate::prs::fetch_merging(gh, &pr.repo, pr.number) {
        Ok(m) => {
            let i = crate::impact::of_pr(&pr.repo, &m, roots);
            eprintln!("[prs] {}: {}", pr.key(), i.line());
            (m.paths(), m.names(), m.head, Some(i))
        }
        Err(e) => {
            eprintln!("[prs] {}: couldn't read what merging it changes: {e:#}", pr.key());
            (vec![], vec![], String::new(), None)
        }
    };
    // Its prediction, by its title and its files: none when it shows it is none. Matched last,
    // just before it is kept: a revision while its diff was read (a second or two) is seen here,
    // and one after it is kept offers it its predictions (`Plans::late_link`).
    let predicted = plans.match_pr(pr, &names);
    let mut real = crate::prscore::real_score(&pr.title, &files);
    if let Some(i) = &impact {
        real = crate::prscore::union(&real, &i.score());
    }
    let mut s = crate::prscore::combine(predicted.as_ref().map(|(_, p)| &p.score), &real, &sha);
    let validation = predicted.as_ref().map(|(_, p)| p.validation());
    s.planned = predicted.map(|(id, p)| format!("{id}#{}", p.n));
    crate::prscore::Scored { score: Some(s), validation, impact }
}

/// A stretch of time as the daemon's looks saw it: each look adds what
/// passed since the one before, two minutes at most: hours the Mac slept
/// or the tower was off count for nothing.
struct Waited {
    ms: u64,
    last_ms: u64,
}

impl Waited {
    fn from(now: u64) -> Waited {
        Waited { ms: 0, last_ms: now }
    }

    /// Still so at `now`: how long by now.
    fn look(&mut self, now: u64) -> u64 {
        self.ms += now.saturating_sub(self.last_ms).min(2 * 60_000);
        self.last_ms = now;
        self.ms
    }

    /// The time since the last look doesn't count.
    fn skip(&mut self, now: u64) {
        self.last_ms = now;
    }
}

fn after_merge(sendq: &sendq::SendQueue, watches: &watch::Watches, pr: &crate::prs::Pr, by: &str) {
    let (who, whom) = match by {
        "mac" => ("the user", " from the Mac"),
        b if b.starts_with("phone:") => ("the user", " from their phone"),
        "tower" => ("the tower", " itself (auto-merge is on: low risk, into dev)"),
        _ => ("someone", " on GitHub"),
    };
    let note = match who {
        "the user" => format!("The user merged PR #{} ({}) into {}.", pr.number, pr.repo, pr.base),
        "the tower" => format!("The tower merged PR #{} ({}) into {} itself: {}.", pr.number, pr.repo, pr.base, automerge::MERGED_WHY),
        _ => format!("PR #{} ({}) into {} was merged on GitHub.", pr.number, pr.repo, pr.base),
    };
    let queued = !pr.session.is_empty()
        && match sendq.add(&pr.session, &note, &[]) {
            Ok(_) => true,
            Err(e) => {
                eprintln!("[prs] couldn't tell {}: {e:#}", pr.session);
                false
            }
        };
    eprintln!("[prs] {} merged by {by}; {} {}", pr.key(), pr.session, if queued { "queued" } else { "not told" });
    let then = if queued {
        format!("I queued it \"{note}\", so it carries on from there.")
    } else {
        "Its session couldn't be told (it has ended or can't be reached).".to_string()
    };
    let msg = format!(
        "[watch] {} ({}): {who} merged {}{whom}. {then} Tell the user in one short line only if there's something more for them to do.",
        pr.session,
        pr.name,
        pr.short()
    );
    watches.news(&pr.session, &pr.name, pr.space.clone(), msg, format!("{} is merged.", pr.short()));
}

impl Daemon {
    fn serve(&self, conn: UnixStream) -> Result<()> {
        let mut reader = BufReader::new(conn.try_clone()?);
        let mut line = String::new();
        // A probe (is it running?) connects and leaves without a word.
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            return Ok(());
        }
        let resp = match serde_json::from_str::<Request>(&line) {
            Ok(req) => self.handle(req),
            Err(e) => Response::err(format!("bad request: {e}")),
        };
        let mut conn = conn;
        let mut out = serde_json::to_string(&resp)?;
        out.push('\n');
        conn.write_all(out.as_bytes())?;
        Ok(())
    }

    fn handle(&self, req: Request) -> Response {
        // A PR held by its name: which one that is, and whose word it is for each.
        let req = match req {
            Request::Hold { id, reason, unhold, by, from } if !crate::decisions::is_id(&id) => return self.hold_prs(&id, &reason, unhold, &by, from.as_deref()),
            req => req,
        };
        // What only the user decides: theirs, or on what they said (`word`).
        let req = match self.on_their_word(req) {
            Ok(r) => r,
            Err(why) => return Response::err(why),
        };
        match req {
            Request::Say { text, interrupt, kind, from, brain: named } => {
                let answer = kind == "answer";
                if !text.trim().is_empty() {
                    timing::mark("text to say came in (tower say or the Stop hook)");
                }
                // Whose words they are: a space's own brain's hook names it,
                // `tower say` from a brain's terminal is that brain's, and
                // everything else goes by the main brain's turn.
                let from_brain = from.as_deref().and_then(brains::name_at);
                let who = named.filter(|b| crate::brains::is_space_brain(b)).or_else(|| from_brain.clone()).unwrap_or_else(brain::name);
                // The brain's final answer (its Stop hook) is usually heard
                // already, as it wrote it. (This reads its transcript, so the
                // turn's kind below is current.)
                let heard = !interrupt && self.narrator.already_said(&who, &text);
                let turn = brain::turn_of(&who);
                // A watch's news, or the brain telling one, waits its turn.
                let kind_word = kind.clone();
                let kind = if kind == "alert" { queue::Kind::Alert } else { narrate::turn_kind_of(&who) };
                let spoken = text::speakable(&text, self.cfg.max_spoken_chars);
                // The brain recommending answers to a session's questions: it stays quiet.
                let quiet = turn.question && kind_word != "alert";
                if quiet && !spoken.is_empty() {
                    eprintln!("[questions] the brain's [question] turn isn't spoken: {spoken:?}");
                }
                // A note turn at a quiet level: what the brain says by the way
                // (`tower say` from its own terminal) is not for the user
                // either. Its final words come from its Stop hook, which
                // knows the turn by its prompt.
                let for_record = kind_word.is_empty()
                    && turn.note
                    && crate::tell::level().quiet()
                    && (from_brain.is_some() || from.as_deref().and_then(crate::hc::get).is_some_and(|t| brain::brain_of(&t).is_some()));
                if for_record && !spoken.is_empty() {
                    eprintln!("[tell] a note turn's words aren't spoken: {spoken:?}");
                }
                let quiet = quiet || for_record;
                if !heard && !spoken.is_empty() && !quiet {
                    self.mouth.say_as(spoken, kind, interrupt);
                }
                // The answer is all in: alerts may follow it.
                if answer && kind == queue::Kind::Reply {
                    self.mouth.answered();
                }
            }
            Request::Hush => self.mouth.hush(),
            Request::Mute { action } => {
                // The mute is the voice setting `off`; unmuting goes back to what it was.
                let to = match action.as_str() {
                    "on" => Some(crate::tell::Voice::Off),
                    "off" => Some(self.mouth.mode()),
                    "toggle" => Some(if self.mouth.muted() { self.mouth.mode() } else { crate::tell::Voice::Off }),
                    "status" | "" => None,
                    _ => return Response::err("mute is on, off, toggle or status"),
                };
                if let Some(voice) = to
                    && let Err(e) = self.set_voice(voice)
                {
                    return Response::err(format!("{e:#}"));
                }
            }
            Request::MacVoice { action } => {
                let on = match action.as_str() {
                    "on" => true,
                    "off" => false,
                    "toggle" => !self.mouth.on_mac(),
                    "status" | "" => self.mouth.on_mac(),
                    _ => return Response::err("mac-voice is on, off, toggle or status"),
                };
                if on != self.mouth.on_mac() {
                    // Kept first: what the tower says and what it keeps agree.
                    if let Err(e) = crate::phone::set_voice_on_mac(on) {
                        return Response::err(format!("keeping it in config.toml: {e:#}"));
                    }
                    self.mouth.set_on_mac(on);
                }
            }
            Request::Talk { action } => self.ears.control(mic::Ctl::Talk(action)),
            Request::Cancel => self.ears.control(mic::Ctl::Cancel),
            Request::Mode { mode } => {
                if !["ptt", "handsfree", "off"].contains(&mode.as_str()) {
                    return Response::err("mode is ptt, handsfree or off");
                }
                self.ears.control(mic::Ctl::Mode(mode));
            }
            Request::Ask { text, space, from } => {
                if let Some(done) = self.asked_by_another(&text, space.as_deref(), from.as_deref()) {
                    return done;
                }
                timing::start("asked");
                // Asked in a space's view: its own brain's, when it has one that can take it.
                if let Err(e) = stt::deliver_to(&self.shared, &self.mouth, &text, ack_delay(&self.cfg), None, "mac", space.as_deref(), false) {
                    return Response::err(brain::spoken_error(&format!("{e:#}")));
                }
            }
            Request::Withdraw { at } => {
                return match brains::withdraw(at) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Watch { terminal, note, account } => {
                return match self.watches.add(&terminal, &note, account) {
                    Ok(address) => Response { ok: true, error: None, state: Some(serde_json::json!({ "address": address })) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Tell { level, voice } => return self.tell(level.as_deref(), voice.as_deref()),
            Request::Act { action, id, force, act, from } => {
                let ok = |v: serde_json::Value| Response { ok: true, error: None, state: Some(v) };
                return match action.as_str() {
                    "record" => match self.acts.record(&act.unwrap_or_default(), from.as_deref()) {
                        Ok(v) => ok(v),
                        Err(e) => Response::err(format!("{e:#}")),
                    },
                    "undo" => match self.undo(id.as_deref(), force, from.as_deref()) {
                        Ok(v) => ok(v),
                        Err(e) => Response::err(e),
                    },
                    "" | "list" => ok(self.acts.list()),
                    _ => Response::err("act is record, undo or list"),
                };
            }
            Request::Missions => return Response { ok: true, error: None, state: Some(self.missions.now()) },
            Request::Review { action, pr, critical, text, from } => {
                return match self.reviews.request(&action, &pr, critical, &text, from.as_deref()) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Impact { pr, verdict, text, from } => {
                return match impact_request(&self.prs, &pr, &verdict, &text, from.as_deref(), &crate::impact::roots) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::ResolvePr { pr, sends, by } => {
                let by = if by.trim().is_empty() { "cli".to_string() } else { by };
                return match pr_key(&self.prs, &pr, None).and_then(|k| self.resolve_pr(&k, sends.as_deref(), &by)) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::TrackPr { pr, session, space, from } => {
                let r = track_request(&self.prs, &pr, session.as_deref(), space.as_deref(), from.as_deref(), &crate::hc::get, &|p| {
                    // Its review, when it is open and has none yet (one tracked new got its own as it was stored).
                    if p.open() && self.reviews.get(&p.key()).is_none() {
                        self.reviews.pr_changed("open", p);
                    }
                    self.reviews.get(&p.key()).map(|r| (r.status.word().to_string(), r.reviewer.clone(), r.line.clone()))
                });
                return match r {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::CantFix { pr, why, from } => {
                let by = from.clone().unwrap_or_else(|| "cli".into());
                return match pr_key(&self.prs, &pr, from.as_deref()).and_then(|k| fixes::cant_fix(&self.prs, &k, &why, &by)) {
                    Ok(p) => Response { ok: true, error: None, state: Some(serde_json::json!({ "pr": p.key(), "fix": p.fix, "line": crate::fixes::line(&p) })) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Youtrack { action, id, no_link } => {
                let r = match action.as_str() {
                    "now" => youtrack::now(&self.prs).map(|did| serde_json::json!({ "did": did })),
                    "try" => youtrack::try_one(&self.prs, &id, !no_link).map(|did| serde_json::json!({ "did": did })),
                    "remove" => youtrack::remove(&self.prs, &id),
                    _ => Err(format!("no youtrack action {action}")),
                };
                return match r {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(e),
                };
            }
            Request::Validate { pr, check, status, evidence, from } => {
                return match validate(&self.prs, &pr, &check, &status, &evidence, from.as_deref()) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Raise { session, why, text, options, detail, from } => return self.raise(&session, &why, &text, &detail, options, from.as_deref()),
            Request::Receipt { text, agenda, from } => return self.receipt(&text, agenda.as_deref(), from.as_deref()),
            Request::Model { model, effort, restart } => return self.model(model.as_deref(), effort.as_deref(), restart),
            Request::Brains { action, space } => {
                let ok = |v: serde_json::Value| Response { ok: true, error: None, state: Some(v) };
                return match action.as_str() {
                    "close" if !space.trim().is_empty() => ok(serde_json::json!({ "ended": self.brains.close(space.trim()) })),
                    "restart" => ok(serde_json::json!({ "restarted": self.brains.restart() })),
                    "" | "list" => ok(serde_json::json!({ "brains": self.shared.with(|s| s.brains.clone()) })),
                    _ => Response::err("brains is list, close <space> or restart"),
                };
            }
            Request::Queue { action, session, text, id, after, start, tag, from } => {
                if action == "start" {
                    return match self.sendq.add_start(&session, &text, &start, &after) {
                        Ok(id) => {
                            let r = self.ledger(id, "", &session, &text, Self::brain_tag(from.as_deref(), tag));
                            Response { ok: true, error: None, state: Some(with_agenda(serde_json::json!({ "id": id, "name": session }), r)) }
                        }
                        Err(e) => Response::err(format!("{e:#}")),
                    };
                }
                return self.queue(&action, &session, &text, id, &after, tag, from.as_deref());
            }
            Request::Agenda { ledger } => return self.agendas.request(&ledger),
            Request::MergeChain { action, id, card, prs, shown, by } => {
                let now = self.decisions.get(&card).into_iter().flat_map(|d| d.prs).map(|p| p.key).collect();
                return match merges::get() {
                    Some(m) => match m.request(&action, &id, &card, &merges::Press { prs: &prs, shown: &shown, now }, if by.is_empty() { "mac" } else { &by }) {
                        Ok(v) => Response { ok: true, error: None, state: Some(v) },
                        Err(e) => Response::err(format!("{e:#}")),
                    },
                    None => Response::err("the tower isn't ready to merge yet"),
                };
            }
            Request::Reopen { action, spaces, dry_run } => {
                return match reopen::get() {
                    Some(r) => match r.request(&action, &spaces, dry_run) {
                        Ok(v) => Response { ok: true, error: None, state: Some(v) },
                        Err(e) => Response::err(format!("{e:#}")),
                    },
                    None => Response::err("the tower keeps nothing to reopen yet"),
                };
            }
            Request::Introduce { action, space, dry_run } => {
                if action == "kick" {
                    self.introducer.kick();
                    return Response { ok: true, error: None, state: None };
                }
                let space = if action == "status" { String::new() } else { space };
                return match self.introducer.request(&space, dry_run) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Agent { mut event } => {
                // Only the terminal's own agent speaks for it (not a `claude -p` it runs).
                let terminal = crate::hc::get(&event.terminal);
                let foreground = terminal.as_ref().and_then(|t| t["foreground"]["pid"].as_u64());
                if !sessions::from_terminals_agent(&event, foreground) {
                    eprintln!("[sessions] {}: {} from another agent inside it (pid {}): not the terminal's", event.terminal, event.event, event.pid);
                    return Response { ok: true, error: None, state: None };
                }
                // A browser call (the PreToolUse hook on browser tools): shown at once.
                if event.event == "browser" {
                    self.running.browser_call(&event.terminal, &event.text, event.at_ms);
                    return Response { ok: true, error: None, state: None };
                }
                // A turn that failed on its account's usage limit is no failure: the session moves on.
                if event.event == "stop-failed" && crate::failover::limit_of(&event.error, &event.text, crate::history::now_ms()).is_some() {
                    event.event = "limited".into();
                }
                // A copy of a conversation (Claude Code's "copy to this account and continue"): which one, by its transcript.
                if event.event == "start" && event.forked_from.is_empty() {
                    event.forked_from = sessions::copy_of(&event.transcript).unwrap_or_default();
                    if !event.forked_from.is_empty() {
                        eprintln!("[sessions] {}: {} goes on as a copy of {}", event.terminal, event.session_id, event.forked_from);
                    }
                }
                // The same conversation resumed in another terminal: where it was before.
                let before = sessions::registry().predecessor(&event);
                let was = sessions::registry().get(&event.terminal);
                let change = sessions::registry().apply(&event);
                if let Some(from) = before {
                    self.carry_over(&from, &event.terminal, terminal.as_ref(), &event.forked_from);
                }
                if let sessions::Change::Limited(text) = &change {
                    let hit = failover::Hit {
                        terminal: event.terminal.clone(),
                        session_id: event.session_id.clone(),
                        transcript: event.transcript.clone(),
                        cwd: event.cwd.clone(),
                        error: event.error.clone(),
                        text: text.clone(),
                        ..Default::default()
                    };
                    let v = self.failover.limited(hit);
                    eprintln!("[failover] {}: {v}", event.terminal);
                }
                // A turn that went through on an account that is out: a limit reset used, or paid usage credits.
                if let Some(turn) = failover::Turn::of(&event, &change, was.as_ref(), sessions::registry().get(&event.terminal).as_ref()) {
                    let v = self.failover.worked(&failover::Turn { t: terminal.clone(), ..turn });
                    if v["back"] == true {
                        eprintln!("[failover] {}: {v}", event.terminal);
                    }
                }
                // A prompt beyond its first instruction: the act that opened it is no longer undone lightly.
                if change == sessions::Change::Prompted {
                    acts::given(&event.terminal, &event.text);
                    self.prompted(&event, terminal.as_ref());
                }
                // A turn that a message of the user's or the tower's started: its reply, paired with it.
                if let sessions::Change::Stopped(said) = &change {
                    self.replied(&event.terminal, terminal.as_ref(), said);
                    // Where a session can't reach another itself, the tower carries it (`crate::relay`).
                    self.relay_turn(&event.terminal, terminal.as_ref(), said);
                    // A Handoff block on a plan's task: what it found feeds the plan.
                    self.plans.handoff(&event.terminal, said);
                }
                if change != sessions::Change::Nothing {
                    self.watches.agent(&event, &change);
                    self.sendq.kick();
                    // A turn that ends is judged at once, before the next instruction follows it in.
                    self.agendas.kick();
                    // A new session: maybe someone joined a space.
                    if change == sessions::Change::Started {
                        self.introducer.kick();
                    }
                    // A space's sessions came or went, or all stopped: its mission may move.
                    if matches!(change, sessions::Change::Started | sessions::Change::Ended | sessions::Change::Stopped(_)) {
                        missions::kick();
                    }
                }
                return Response { ok: true, error: None, state: None };
            }
            Request::Limited { hit } => {
                let v = self.failover.limited(hit);
                return Response { ok: true, error: None, state: Some(v) };
            }
            Request::JobRunning { terminal, action, what, pid, until, minutes } => {
                let r = if action == "wait" {
                    self.running.wait(&terminal, &what, &until, minutes)
                } else {
                    running::dispatch(Some(&self.running), &terminal, &action, &what, pid)
                };
                return match r {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response { ok: false, error: Some(format!("{e:#}")), state: None },
                };
            }
            Request::Failover { action, target, account } => {
                let v = match action.as_str() {
                    "" | "status" | "list" => Ok(self.failover.status()),
                    "move" => self.failover.move_by_hand(target.trim(), Some(account.trim()).filter(|a| !a.is_empty())),
                    "clear" => self.failover.clear(&target),
                    other => Err(anyhow::anyhow!("tower failover {other}: use status, move or clear")),
                };
                return match v {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Progress { session, question, by, from } => {
                return match progress::ask(&session, &question, if by.is_empty() { "user" } else { &by }, Some(from.as_str()).filter(|f| !f.is_empty())) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Sessions => {
                let all = sessions::registry().all();
                return Response { ok: true, error: None, state: Some(serde_json::json!({ "sessions": all })) };
            }
            Request::Status => {}
            Request::Questions => {
                let v: Vec<serde_json::Value> = self.asks.list().iter().map(|s| serde_json::to_value(s).unwrap_or_default()).collect();
                return Response { ok: true, error: None, state: Some(serde_json::json!({ "questions": v })) };
            }
            Request::Decisions { space, all } => {
                // As it stands now: a space may have been muted a moment ago, a PR merged on GitHub.
                self.prs.look_now();
                self.decisions.refresh();
                return Response { ok: true, error: None, state: Some(self.decisions.list(space.as_deref(), all)) };
            }
            // A decision's id (its question sets, its sessions or its task get the answer), a question set's, or a session's address.
            Request::Answer { target, answers, submit, from, .. } => return self.answer_decision(&target, &askback::signed(answers, from.as_deref()), submit),
            Request::Dismiss { id, shown, .. } if crate::decisions::is_id(&id) => return self.dismiss_decision(&id, &shown),
            // With a reason: a tower's own raise that is moot. Else an answer that is still on its way.
            Request::TakeBack { id, why, from, .. } if !why.trim().is_empty() => return self.take_back_raise(&id, &why, from.as_deref()),
            Request::TakeBack { id, said, by, from, .. } => return self.take_back_said(&id, &said, &by, from.as_deref()),
            Request::Explain { id, question, text, from } => {
                return askback::explain(&self.decisions, &id, question, &text, &self.who_is(from.as_deref())).map_or_else(Response::err, |v| Response { ok: true, error: None, state: Some(v) });
            }
            Request::Hold { id, reason, unhold, by, from } => return self.hold(&id, &reason, unhold, &by, from.as_deref()),
            Request::BehaviorsChanged { by, change, from } => self.behaviors_changed(&by, &change, from.as_deref()),
            Request::PrMerged { pr, by } => {
                // GitHub says whether it is merged; only then is anyone told.
                return match self.prs.report_merged(&pr, &by) {
                    Some(_) => Response { ok: true, error: None, state: None },
                    None => Response::err(format!("{pr} isn't an open PR the tower knows, or GitHub doesn't say it's merged")),
                };
            }
            Request::Dismiss { id, .. } => {
                return match self.asks.dismiss(&id) {
                    Ok(()) => Response { ok: true, error: None, state: None },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Policy { policy } => {
                if !["normal", "keep-moving", "ask-everything"].contains(&policy.as_str()) {
                    return Response::err("policy is normal, keep-moving or ask-everything");
                }
                self.asks.set_policy(&policy);
            }
            Request::Recommend { id, recs, decision, reason, none, risk, risk_why, confidence, confidence_why, asks, from } => {
                let who = from.as_deref().and_then(brains::name_at);
                let said = crate::questions::Said { risk: risk.as_deref().and_then(crate::scoring::Risk::parse), risk_why, confidence, confidence_why, asks };
                return match self.asks.recommend_from(who.as_deref(), &id, &recs, decision.as_deref(), &reason, none, &said) {
                    Ok(set) => Response { ok: true, error: None, state: Some(serde_json::to_value(set).unwrap_or_default()) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Screenshots => load_screenshots(&self.shared),
            Request::Plan { action, id, body, .. } if action == "remap" => {
                return match remap_plan_pr(&self.plans, &self.prs, &id, body.as_ref()) {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            plan @ Request::Plan { .. } => return self.plans.request(&plan),
            Request::Phone { action, arg } => {
                let info = match action.as_str() {
                    "on" => {
                        // The config as it is now: `tower phone enable` just wrote it.
                        let cfg = Config::load().map(|c| c.lan).unwrap_or_else(|_| self.cfg.lan.clone());
                        match self.lan.start(&cfg) {
                            Ok(_) => Ok(self.lan.info()),
                            Err(e) => Err(e),
                        }
                    }
                    "off" => {
                        self.lan.stop();
                        Ok(self.lan.info())
                    }
                    "pair" => self.lan.pair(),
                    "revoked" => {
                        self.lan.revoked(&arg);
                        Ok(self.lan.info())
                    }
                    // `<device id>`: its route changed on file.
                    "route" => {
                        self.lan.route_changed(&arg);
                        Ok(self.lan.info())
                    }
                    // A network was named in config.toml (`tower phone network name`, Settings), or a device renamed.
                    "renamed" => {
                        self.lan.renamed();
                        Ok(self.lan.info())
                    }
                    _ => Ok(self.lan.info()),
                };
                return match info {
                    Ok(v) => Response { ok: true, error: None, state: Some(v) },
                    Err(e) => Response::err(format!("{e:#}")),
                };
            }
            Request::Quit => {
                let _ = std::fs::remove_file(config::socket_path());
                self.shared.update(|s| {
                    s.mic = "closed".into();
                    s.running = false;
                });
                std::process::exit(0);
            }
        }
        Response { ok: true, error: None, state: Some(self.shared.json()) }
    }
}

/// The state's list of recent screenshots, from the history.
fn load_screenshots(shared: &Shared) {
    let entries = crate::history::load();
    let list: Vec<serde_json::Value> =
        crate::screenshots::recent(&entries, crate::screenshots::RECENT).into_iter().map(crate::screenshots::row).collect();
    shared.update(|s| s.screenshots = list);
}

impl Daemon {
    /// The behaviors changed: the state, the phones, a card in the chat, and
    /// the brains (each told to read its own instructions again, but the
    /// one that made the change: `from`, the terminal the command ran in).
    fn behaviors_changed(&self, by: &str, change: &serde_json::Value, from: Option<&str>) {
        let summary = crate::behaviors::Store::open().summary();
        self.shared.update(|s| s.behaviors = summary);
        self.lan.hub().broadcast("behaviors", change.clone());
        let title = change["title"].as_str().unwrap_or("").to_string();
        let verb = match change["op"].as_str().unwrap_or("") {
            "add" => "Added",
            "edit" => "Changed",
            "enable" => "Turned on",
            "disable" => "Turned off",
            "remove" => "Removed",
            "undo" => "Undid the last change to",
            other => other,
        }
        .to_string();
        let diff = change["diff"].as_str().map(String::from);
        crate::history::later(move || {
            crate::history::append(crate::history::Entry {
                kind: "behavior".into(),
                text: format!("{verb} a behavior: {title}"),
                diff,
                ..Default::default()
            })
        });
        // The main brain changing them from its own terminal says `by: brain` (an older caller names no terminal).
        let except = from.map(String::from).or_else(|| (by == "brain").then(brain::name));
        let _ = brains::reread(&format!("{} \"{}\"", change["op"].as_str().unwrap_or("changed"), change["title"].as_str().unwrap_or("")), except.as_deref());
    }
}

impl Daemon {
    /// `tower queue`: add (sent now when the session is free), list, cancel.
    /// The agenda ledger takes on what the queue just did.
    fn ledger(&self, queue_id: u64, session: &str, name: &str, text: &str, tag: Option<crate::agenda::Tag>) -> Option<crate::agenda::Registered> {
        // Id 0: nothing was queued, its answer was pressed on its screen (a
        // folder-trust question's yes or no): no task of anyone's.
        if queue_id == 0 {
            return None;
        }
        self.agendas.register(crate::agenda::Reg { queue_id, session: session.into(), name: name.into(), text: text.into(), tag: tag.unwrap_or_default(), session_space: None })
    }

    /// Who ran it, when a brain did (`from`: its terminal): which brain, its
    /// space, and whether it was on a note of the tower's rather than the
    /// user's words (its latest prompt, as its hooks said: the user's come
    /// in as `[voice] …`, the tower's notes as `[session] …`, `[agenda] …`).
    fn brain_tag(from: Option<&str>, tag: Option<crate::agenda::Tag>) -> Option<crate::agenda::Tag> {
        let Some(t) = from.map(str::trim).filter(|f| !f.is_empty()).and_then(crate::hc::get) else { return tag };
        let Some(brain) = brain::brain_of(&t) else { return tag };
        let mut tag = tag.unwrap_or_default();
        tag.brain_space = brains::space_of(&brain).or_else(|| crate::spaces::space_of(&t).filter(|_| brain != brain::name()));
        let address = t["address"].as_str().unwrap_or("");
        // Its turn as the tower gave it (the tower types both the user's words and its own notes in;
        // a busy brain's, as its transcript took them): on anything but the user's words, a relay.
        // (A brain's hooks may say nothing of it: they are a session's.)
        tag.relay = brain::turn_of(brain).user == Some(false) || sessions::registry().get(address).is_some_and(|s| crate::agenda::is_note(&s.prompt));
        tag.brain = Some(brain.to_string());
        Some(tag)
    }

    #[allow(clippy::too_many_arguments)]
    fn queue(&self, action: &str, session: &str, text: &str, id: Option<u64>, after: &[u64], tag: Option<crate::agenda::Tag>, from: Option<&str>) -> Response {
        let ok = |v: serde_json::Value| Response { ok: true, error: None, state: Some(v) };
        match action {
            "retarget" => match id.map(|id| self.sendq.retarget(id, session, by_a_session(from))) {
                Some(Ok(item)) => ok(serde_json::json!({ "retargeted": item })),
                Some(Err(e)) => Response::err(format!("{e:#}")),
                None => Response::err("retarget needs an id and a session"),
            },
            "force" => match id.map(|id| self.sendq.force(id)) {
                Some(Ok(item)) => ok(serde_json::json!({ "forced": item })),
                Some(Err(e)) => Response::err(format!("{e:#}")),
                None => Response::err("force needs an id"),
            },
            "track" => match self.sendq.track(session, text) {
                Ok(id) => {
                    let name = crate::hc::get(session).map(|t| crate::hc::spoken_name(&t)).unwrap_or_default();
                    let r = self.ledger(id, session, &name, text, Self::brain_tag(from, tag));
                    ok(with_agenda(serde_json::json!({ "id": id, "session": session }), r))
                }
                Err(e) => Response::err(format!("{e:#}")),
            },
            "add" => {
                // Who queued it: another agent session (not a brain, not the
                // user) writes a message, it doesn't hand out work; and so
                // does one brain writing to another (a space's own handing
                // the main one what crosses spaces).
                let caller = from.map(str::trim).filter(|f| !f.is_empty()).and_then(crate::hc::get);
                let receiver = crate::hc::get(session);
                let route = crate::peers::route_between(caller.as_ref(), receiver.as_ref(), crate::tell::level(), text);
                // A session writing to the tower reaches its own space's tower, when its space has one.
                let own = match &route {
                    crate::peers::Route::Message { from } => {
                        let is_main = |t: &serde_json::Value| crate::hc::name(t).is_some_and(|n| n == brain::NAME || n == brain::name());
                        let from_brain = caller.as_ref().is_some_and(|t| brain::brain_of(t).is_some());
                        brains::own_tower_of(from.space.as_deref(), from_brain, receiver.as_ref().is_some_and(is_main))
                    }
                    _ => None,
                };
                let (session, receiver) = match own {
                    Some(address) => {
                        eprintln!("[queue] a message for the tower from {}: to its space's own ({address})", caller.as_ref().and_then(|t| t["address"].as_str()).unwrap_or(""));
                        let t = crate::hc::get(&address);
                        (address, t)
                    }
                    None => (session.to_string(), receiver),
                };
                let session = session.as_str();
                let added = match &route {
                    crate::peers::Route::Message { from } => {
                        // To a brain it is a note from that session, not something the user said.
                        let to_brain = receiver.as_ref().is_some_and(|t| brain::brain_of(t).is_some());
                        let text = if to_brain { crate::peers::for_brain(from, text) } else { text.to_string() };
                        self.sendq.add_from(session, &text, after, from)
                    }
                    crate::peers::Route::Instruction { text } => {
                        let added = self.sendq.add_by(session, text, after, caller.as_ref().and_then(brain::brain_of));
                        // A brain passing something on after the user spoke to it: maybe their answer to the session's question.
                        if let (Ok((_, address, _)), Some(brain)) = (&added, caller.as_ref().and_then(brain::brain_of)) {
                            self.relayed(brain, address, text);
                            self.answered_by_tower(brain, address, text);
                        }
                        added
                    }
                };
                let (id, address, name, mut v) = match added {
                    Ok((sendq::Added::Sent { id }, address, name)) => {
                        let mut v = serde_json::json!({ "sent": true, "id": id, "session": address, "name": name });
                        // Typed in while it works (a message between sessions): it reads it when that turn ends.
                        if self.sendq.typed_while_working(id) {
                            v["while_working"] = true.into();
                        }
                        (id, address, name, v)
                    }
                    Ok((sendq::Added::Queued { id, position, status }, address, name)) => {
                        let v = serde_json::json!({ "sent": false, "id": id, "position": position, "status": status, "session": address, "name": name });
                        (id, address, name, v)
                    }
                    Err(e) => return Response::err(format!("{e:#}")),
                };
                match route {
                    // No task, no watch, no word to the brain: only the message.
                    crate::peers::Route::Message { from } => {
                        v["peer"] = true.into();
                        v["from"] = from.address.clone().into();
                        eprintln!("[queue] #{id} is a message from {} to {address}", from.address);
                        ok(v)
                    }
                    crate::peers::Route::Instruction { text } => {
                        // More work for a session the tower just opened: its act is no longer undone lightly.
                        acts::given(&address, &text);
                        // A session's own (while the tower tells everything, a task): who sent it, so it is no request of the user's.
                        let mut tag = Self::brain_tag(from, tag).unwrap_or_default();
                        tag.from = caller.as_ref().and_then(crate::peers::sender_of).map(|s| s.address);
                        let r = self.ledger(id, &address, &name, &text, Some(tag));
                        ok(with_agenda(v, r))
                    }
                }
            }
            "list" => ok(serde_json::json!({ "items": self.sendq.items(), "in_the_way": self.sendq.covered_up() })),
            "cancel" => match id.map(|id| self.sendq.cancel_by(id, by_a_session(from))) {
                Some(Ok(item)) => ok(serde_json::json!({ "cancelled": item })),
                Some(Err(e)) => Response::err(format!("{e:#}")),
                None => Response::err("cancel needs an id"),
            },
            _ => Response::err("queue is add, list, cancel, retarget or force"),
        }
    }
}

/// Whether a session (a tower too) asks, as far as anybody can tell: in a
/// terminal of Herdr's one may run that the tower doesn't know (yet). A
/// window's button and a plain shell are the user's.
fn by_a_session(from: Option<&str>) -> bool {
    from.is_some() && !crate::peers::by_button(from)
}

impl Daemon {
    /// The user's "Resolve conflicts" on PR `key` (`fixes::resolve`), with
    /// this daemon's queue and sessions: the PR's view, its fix, its chip's
    /// line, and whether someone was asked now (false: one is on it already).
    /// `shown`: what the card showed that button to send, when its sender says so.
    pub fn resolve_pr(&self, key: &str, shown: Option<&str>, by: &str) -> anyhow::Result<serde_json::Value> {
        let hands = fixes::Real { sendq: self.sendq.clone(), gh: self.prs.gh().to_path_buf(), decisions: self.decisions.clone() };
        let (pr, asked) = fixes::resolve(&self.prs, &hands, key, shown, by, crate::history::now_ms())?;
        Ok(serde_json::json!({ "pr": pr.view(), "fix": pr.fix, "line": crate::fixes::line(&pr), "asked": asked }))
    }

    /// `tower tell`: how much the user is told. Kept in config.toml, shown
    /// in the state, and the brain reads its instructions again (they say
    /// what a note is at this level).
    fn tell(&self, level: Option<&str>, voice: Option<&str>) -> Response {
        let (was, voice_was) = (crate::tell::level(), self.mouth.voice());
        // Both words are read before either is kept: a bad one changes nothing.
        let parsed = (|| -> Result<_> { Ok((level.map(crate::tell::parse).transpose()?, voice.map(crate::tell::parse_voice).transpose()?)) })();
        let (level, voice) = match parsed {
            Ok(p) => p,
            Err(e) => return Response::err(format!("{e:#}")),
        };
        let mut v = serde_json::json!({ "level": was.word(), "voice": voice_was.word() });
        if let Some(voice) = voice {
            if let Err(e) = self.set_voice(voice) {
                return Response::err(format!("{e:#}"));
            }
            v["voice"] = voice.word().into();
            v["voice_was"] = voice_was.word().into();
        }
        if let Some(level) = level {
            if let Err(e) = crate::tell::set(level) {
                return Response::err(format!("keeping it in config.toml: {e:#}"));
            }
            self.shared.update(|s| s.tell_level = level.word().into());
            eprintln!("[tell] {was} -> {level}");
            // Told even when the level is the same: every brain's instructions were just written again.
            let _ = brains::reread(&format!("how much the tower tells the user is \"{level}\" now (it was \"{was}\")"), None);
            v["level"] = level.word().into();
            v["was"] = was.word().into();
        }
        Response { ok: true, error: None, state: Some(v) }
    }

    /// What the tower says out loud (`tower tell --voice`, `tower mute`):
    /// kept in config.toml first, so what it does and what it keeps agree.
    fn set_voice(&self, voice: crate::tell::Voice) -> Result<()> {
        let was = self.mouth.voice();
        crate::tell::set_voice(voice).context("keeping it in config.toml")?;
        self.mouth.set_voice(voice)?;
        if was != voice {
            eprintln!("[tell] voice: {was} -> {voice}");
        }
        Ok(())
    }

    /// `tower model`: the model and effort every brain is started on, kept
    /// in config.toml (`[brains]`). Nothing is typed into a running brain: a
    /// change applies when it starts, and `restart` restarts those that run.
    fn model(&self, model: Option<&str>, effort: Option<&str>, restart: bool) -> Response {
        let parsed = (|| -> Result<(Option<String>, Option<String>)> { Ok((model.map(crate::brains::parse_model).transpose()?, effort.map(crate::brains::parse_effort).transpose()?)) })();
        let (model, effort) = match parsed {
            Ok(p) => p,
            Err(e) => return Response::err(format!("{e:#}")),
        };
        if model.is_some() || effort.is_some() {
            if Config::load().is_ok_and(|c| c.brain == "codex") {
                return Response::err("the tower's brain is Codex here (brain = \"codex\"): its model comes from codex_model, codex_effort and codex_args in config.toml");
            }
            if let Err(e) = crate::brains::set(model.as_deref(), effort.as_deref()) {
                return Response::err(format!("keeping it in config.toml: {e:#}"));
            }
            eprintln!("[brains] the model is set: {} {}", model.as_deref().unwrap_or("(as it was)"), effort.as_deref().unwrap_or("(effort as it was)"));
        }
        let restarted = if restart { self.brains.restart() } else { vec![] };
        self.brains.publish();
        let mut v = self.brains.model();
        v["restarted"] = serde_json::json!(restarted);
        Response { ok: true, error: None, state: Some(v) }
    }

    /// `tower undo [<id>]`: ends what an act opened (see `crate::acts`),
    /// with this daemon's queue, ledger, watches and missions.
    /// `from`: the terminal the command ran in (none: a window, a phone).
    fn undo(&self, id: Option<&str>, force: bool, from: Option<&str>) -> Result<serde_json::Value, crate::acts::Refused> {
        let hands = acts::Real { sendq: &self.sendq, agendas: &self.agendas, watches: &self.watches, decisions: &self.decisions, missions: &self.missions };
        let v = self.acts.undo(id, force, &hands)?;
        // The brain that opened it hears what was undone, unless it ran the undo itself.
        let by = from.map(str::trim).filter(|f| !f.is_empty()).and_then(|f| brains::name_at(f).or_else(|| crate::hc::get(f).and_then(|t| brain::brain_of(&t).map(String::from))));
        // (A space's own brain that went with its space has nothing left to hear.)
        let went = v["space_closed"] == true && v["act"]["by"].as_str().is_some_and(crate::brains::is_space_brain);
        if let Some(note) = crate::acts::undone_note(&v["act"], by.as_deref()).filter(|_| !went) {
            eprintln!("[acts] telling the brain that opened it: {}", crate::agenda::clip(&note.msg, 160));
            self.watches.tell_agenda(note);
        }
        // The spaces and their sessions as they stand now.
        missions::kick();
        Ok(v)
    }

    /// `tower raise`: a decision for the user (`decisions`), kept in the
    /// history (kind `raised`), shown and said once, as a session that needs
    /// the user is. The very same raise while its card is open (or a merge
    /// whose card the tower shows) is that card and says nothing, unless the
    /// tower tells everything (`decisions::Book::raise`).
    fn raise(&self, session: &str, why: &str, text: &str, detail: &str, options: Option<serde_json::Value>, from: Option<&str>) -> Response {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Response::err("tower raise <session> --why \"<category>\" \"<the decision, one line>\"");
        }
        let options = options.filter(|o| !o.is_null());
        let choices = match options.as_ref().map(crate::decisions::options_from) {
            Some(Ok(o)) => o,
            Some(Err(e)) => return Response::err(format!("{e:#}")),
            None => vec![],
        };
        // A session that has ended can still be what a decision is about; nobody waits there.
        let t = crate::hc::get(session);
        let live = t.as_ref().is_some_and(|t| t["state"] == "live");
        let address = t.as_ref().and_then(|t| t["address"].as_str().map(String::from)).unwrap_or_else(|| session.to_string());
        let name = t.as_ref().map(crate::hc::spoken_name).unwrap_or_else(|| session.to_string());
        // What a space's own brain raises is that space's, whatever session it names.
        let space = from.and_then(brains::name_at).and_then(|b| brains::space_of(&b)).or_else(|| t.as_ref().and_then(crate::spaces::space_of));
        // It waits on this unless it works on something else meanwhile.
        let waiting = t.as_ref().is_none_or(|t| crate::hc::status(t) != crate::hc::SessionStatus::Working);
        let who = live.then(|| crate::decisions::Who { waiting, ..crate::decisions::Who::new(&address, &name) });
        // A dev deploy, or the deploy label on a PR into dev: the tower says yes to that itself
        // (`deploys`), and tells the session; nothing is raised. Held back by a migration or the
        // user's word to wait, the card says so.
        let mut detail = detail.to_string();
        if let Some(set) = crate::deploys::raised(&address, space.as_deref(), &text, &detail, &choices).filter(|_| live && self.asks.policy() != "ask-everything") {
            match self.asks.deploy_read(&set) {
                Some(crate::deploys::Read::Yes(yes)) => match self.deploy_yes(&address, &name, space.as_deref(), &text, &yes, t.as_ref().and_then(crate::hc::turn)) {
                    Ok(told) => return told,
                    // It can't be told: the user's after all, never lost.
                    Err(e) => {
                        eprintln!("[deploys] {address}: the tower's yes couldn't be sent, so it is raised: {e:#}");
                        detail = format!("{}couldn't tell {name}: {e:#}.\n\n{detail}", crate::deploys::HELD).trim().to_string();
                    }
                },
                Some(crate::deploys::Read::Held(held)) => detail = format!("{}{held}.\n\n{detail}", crate::deploys::HELD).trim().to_string(),
                None => {}
            }
        }
        let detail = detail.as_str();
        // A merge it asks for of a PR it links to: that PR is the tower's to track (as its turn's end
        // would have found it; a session that keeps a background shell never seemed to end one), so
        // the user gets its merge card, and the raise goes into it or ends with the PR.
        let merge = why.trim().eq_ignore_ascii_case("merge");
        if merge
            && live
            && let Some(store) = crate::prs::daemon()
        {
            let linked = crate::decisions::merge_links(&text, detail);
            if !linked.is_empty() {
                store.mentioned(&linked, &address, &name, space.as_deref(), true);
            }
        }
        // (Who raised it isn't known: the session itself, so never on a card for the whole account.)
        let by_tower = from.and_then(crate::hc::get).is_some_and(|t| brain::brain_of(&t).is_some());
        let (raised, d, told) =
            self.decisions.raise(crate::decisions::Raise { space: space.clone(), who, why: why.trim().to_string(), text: text.clone(), detail: crate::hc::clean(detail), options: choices, by_tower });
        self.decisions.note_raiser(&raised.id, &word::raiser(from), !raised.fresh);
        let entry = crate::history::Entry {
            kind: "raised".into(),
            id: Some(raised.id.clone()),
            session: Some(address.clone()),
            name: Some(name.clone()),
            space: space.clone(),
            account: t.as_ref().and_then(crate::accounts::of_terminal),
            why: Some(why.trim().to_string()).filter(|w| !w.is_empty()),
            options,
            text: text.clone(),
            // Raised again: for the record only.
            record: !raised.fresh,
            ..Default::default()
        };
        crate::history::later(move || crate::history::append(entry));
        // Its PR merged or closed already, or has its merge card: settled now, not at the PR's next change.
        if merge && let Some(store) = crate::prs::daemon() {
            sync_merges(&self.decisions, store);
        }
        let now_d = self.decisions.get(&raised.id);
        let settled = now_d.as_ref().filter(|d| d.closed_ms.is_some()).map(|d| d.answer.clone());
        // A merge raise isn't shown on its own: it waits for its PR's merge card, or went into it.
        // Whoever raised it is told so in its answer, and the session it is about too, when that is another.
        let reply = now_d.as_ref().and_then(|d| crate::decisions::merge_raise_reply(d, settled.as_deref()));
        let by_itself = from.is_some_and(|f| f == address || t.as_ref().is_some_and(|t| t["id"].as_str() == Some(f)));
        let noted = match &reply {
            Some(text) if live && raised.fresh && !by_itself => match self.sendq.add(&address, &format!("[tower] Your merge raise: {text}"), &[]) {
                Ok(_) => true,
                Err(e) => {
                    eprintln!("[tell] couldn't tell {address} about its merge raise: {e:#}");
                    false
                }
            },
            _ => false,
        };
        // What is asked, and what the tower would pick.
        let pick = d.pick().filter(|_| raised.fresh).map(|o| o.label.clone());
        let told = told && settled.is_none() && self.watches.raise(&address, &crate::decisions::said(&name, &text, pick.as_deref()));
        eprintln!(
            "[tell] raised for the user ({why}) about {address}: {text} ({}, {})",
            raised.id,
            if raised.fresh { "new" } else if raised.folded { "already in front of them" } else { "again" }
        );
        Response {
            ok: true,
            error: None,
            state: Some(serde_json::json!({
                "raised": true, "id": raised.id, "new": raised.fresh, "folded": raised.folded, "kind": d.kind.word(), "title": d.title, "detail": d.detail,
                "count": raised.count, "waiting": raised.waiting, "session": address, "name": name, "space": space, "why": why, "told": told, "settled": settled,
                "held": reply.is_some() && settled.is_none(), "next": reply, "noted_session": noted,
            })),
        }
    }

    /// The tower's own yes to a dev deploy (or the deploy label) a brain
    /// raised about `address`: the session is told, it is written down as
    /// answered for the user, and whoever raised it hears so. Told a moment
    /// ago already (its own question, another raise): not sent again.
    fn deploy_yes(&self, address: &str, name: &str, space: Option<&str>, text: &str, yes: &crate::questions::RuleYes, turn: Option<u64>) -> Result<Response> {
        let say = yes.choice["other"].as_str().unwrap_or(&yes.label).to_string();
        let again = self.asks.deploy_told_lately(address, turn, text);
        if !again {
            let (added, to, named) = self.sendq.add(address, &format!("[tower] {say}"), &[])?;
            let (sendq::Added::Sent { id } | sendq::Added::Queued { id, .. }) = added;
            self.ledger(id, &to, &named, &say, None);
            self.asks.deploy_told(address, turn, text);
            let line = format!("answered for you: {text} -> {}, because {}", yes.label, yes.why);
            eprintln!("[deploys] raised about {address}{}: {line}", space.map(|s| format!(" in {s}")).unwrap_or_default());
            let record = crate::tell::for_record(crate::tell::level(), "auto");
            let a = address.to_string();
            crate::history::later(move || crate::history::record_session_as("answered", &a, &line, Some("auto"), record));
        }
        Ok(Response {
            ok: true,
            error: None,
            state: Some(serde_json::json!({
                "raised": false, "new": false, "answered": true, "answer": say, "session": address, "name": name, "space": space,
                "next": format!("Nothing was raised: {}. {name} was told{}: \"{say}\" Don't raise or say it.", yes.why, if again { " already" } else { "" }),
            })),
        })
    }

    /// `tower answer <decision>` (see `decisions::Decisions::answer_with`),
    /// carried out with this daemon's question sets, queue and ledger. The
    /// Mac's cards and the phone come through here alike.
    /// Words typed on a card that may ask something back are read first
    /// (`askback`): a question leaves it open and goes to its space's tower.
    /// An answer to a question set (`target`) is its card's (`askback::given`).
    fn decide(&self, target: &str, body: &serde_json::Value, submit: bool) -> Result<serde_json::Value, decisions::Refused> {
        let me = self.clone();
        let hands = askback::Hands {
            reads: askback::model(),
            ask: Box::new(|space, text| brains::note(space, text, true)),
            carry: Arc::new(move |id, body| me.decide_now(id, body, submit)),
        };
        askback::given(&self.decisions, &self.asks, target, body, submit, hands)
    }

    /// Carries an answer out, as it stands.
    fn decide_now(&self, id: &str, body: &serde_json::Value, submit: bool) -> Result<serde_json::Value, decisions::Refused> {
        let asked_ms = self.decisions.get(id).map_or(0, |d| d.asked_ms());
        let send = |session: &str, text: &str| -> Result<serde_json::Value> {
            let (added, address, name) = self.sendq.add_for_card(session, text, id, asked_ms)?;
            let (queue_id, now) = match added {
                sendq::Added::Sent { id } => (id, true),
                sendq::Added::Queued { id, .. } => (id, false),
            };
            self.ledger(queue_id, &address, &name, text, None);
            Ok(serde_json::json!({ "session": address, "name": name, "queue_id": queue_id, "sent": now }))
        };
        let agenda = |c: &crate::agenda::Cmd| self.agendas.by_the_user(c);
        let reopen = |p: &crate::reopen::Pick| -> anyhow::Result<serde_json::Value> {
            match reopen::get() {
                Some(r) => r.answer(p),
                None => anyhow::bail!("the tower keeps nothing to reopen yet"),
            }
        };
        let accounts = |wait: bool| -> anyhow::Result<serde_json::Value> {
            match failover::get() {
                Some(f) => f.answer(wait),
                None => anyhow::bail!("the tower isn't moving sessions between accounts"),
            }
        };
        let plan = |plan: &str, what: &str, answer: &str| self.plans.from_card(plan, what, answer);
        let was = self.decisions.get(id);
        let done = self.decisions.answer_with(id, body, submit, &decisions::Carry { asks: &self.asks, send: &send, agenda: &agenda, reopen: &reopen, accounts: &accounts, plan: &plan })?;
        // What they say on a card a brain raised counts as an answer to what it asks (`standing`), and
        // about a dev deploy as their word to wait or go. (A question's own card: `Asks::answer_as`.)
        if let Some(d) = was.filter(crate::decisions::Decision::raised_by_a_brain)
            && let Some(answer) = done["answer"].as_str()
        {
            let agreed = body["choice"].as_u64().and_then(|n| d.options.get(n as usize)).is_some_and(|o| o.pick);
            let session = d.sessions.first().map(|w| w.address.clone()).unwrap_or_default();
            self.asks.raised_answered(&session, d.space.as_deref(), &d.title, &d.detail, answer, agreed);
        }
        Ok(done)
    }

    fn answer_decision(&self, id: &str, body: &serde_json::Value, submit: bool) -> Response {
        match self.decide(id, body, submit) {
            Ok(v) => Response { ok: true, error: None, state: Some(v) },
            Err(e) => Response::err(e),
        }
    }

    /// `tower dismiss <decision>`: out of the queue, with nothing sent. A
    /// question's sets are dismissed with it.
    /// `tower hold` / `tower unhold`, the card's Hold: who held it is `by`,
    /// or the brain whose terminal asked (it heard the user say so), else `cli`.
    fn hold(&self, id: &str, reason: &str, unhold: bool, by: &str, from: Option<&str>) -> Response {
        let by = match by.trim() {
            "" => from.and_then(brains::name_at).unwrap_or_else(|| "cli".into()),
            b => b.to_string(),
        };
        match self.decisions.hold_with(id, reason, unhold, &by) {
            Ok(v) => Response { ok: true, error: None, state: Some(v) },
            // (It is over, and their word counts for its merge.)
            Err(decisions::Refused::MergeWaits(says)) => Response { ok: true, error: None, state: Some(serde_json::json!({ "id": id, "hold": null, "says": says })) },
            Err(e) => Response::err(e),
        }
    }

    /// `tower pr hold` / `tower pr unhold`, for the PR that `name` means (`hold_named`).
    fn hold_prs(&self, name: &str, reason: &str, unhold: bool, by: &str, from: Option<&str>) -> Response {
        let terminal = from.and_then(|f| crate::hc::get(f.trim()));
        let space = terminal.as_ref().and_then(crate::spaces::space_of);
        let here = || terminal.as_ref().and_then(reviews::repo_of_terminal).and_then(|d| crate::prs::repo_at(&d));
        let who = match by.trim() {
            "" => from.and_then(brains::name_at).unwrap_or_else(|| "cli".into()),
            b => b.to_string(),
        };
        let may = |k: &str| {
            let one = Request::Hold { id: k.into(), reason: reason.into(), unhold, by: by.into(), from: from.map(String::from) };
            self.on_their_word(one).map(|_| ())
        };
        hold_named(&self.decisions, &self.prs, name, &NamedFrom { from, space: space.as_deref(), here: &here }, reason, unhold, &who, auto_merge_on(), &may)
    }

    /// `tower take-back`, Undo on a card: an answer that is still on its way
    /// (`Decisions::take_back_with`, `Asks::take_back`), on whose `word`.
    fn take_back(&self, id: &str, word: &asks::Word) -> Result<serde_json::Value, decisions::Refused> {
        if !crate::decisions::is_id(id) {
            let p = self.asks.take_back(id, word).map_err(|why| decisions::Refused::NotBack { id: id.to_string(), why })?;
            return Ok(serde_json::json!({ "ok": true, "id": id, "state": "open", "taken_back": [p.session], "went_in": [], "own": p.own }));
        }
        let cancel = |n: u64| match self.sendq.cancel(n) {
            Ok(_) => Ok(()),
            Err(_) => Err(asks::NotBack::WentIn(match self.sendq.fact(n) {
                crate::agenda::QueueFact::Delivered { at_ms, .. } => Some(at_ms),
                _ => None,
            })),
        };
        self.decisions.take_back_with(id, word, &self.asks, &cancel)
    }

    /// Who runs a command there, as a card names them: a tower, a session by its name, or a terminal.
    fn who_is(&self, from: Option<&str>) -> String {
        if from.and_then(brains::name_at).is_some() {
            return askback::TOWER.into();
        }
        let session = from.and_then(|f| self.shared.with(|s| s.agents.iter().find(|a| a.address == f).map(|a| if a.name.is_empty() { f.to_string() } else { a.name.clone() })));
        session.unwrap_or_else(|| "a terminal".into())
    }

    /// `take_back`, as a request asks for it. The user's own answer only by
    /// their tap (`by`: the Mac, a phone), or by a session (a space's tower
    /// too) with words they said to it since they answered. A terminal the
    /// tower knows no session in is nobody's word: a session may run there.
    fn take_back_said(&self, id: &str, said: &str, by: &str, from: Option<&str>) -> Response {
        let brain = from.and_then(brains::name_at);
        // (What it heard is kept by its name for a brain, by its terminal for any other session.)
        let session = || from.and_then(|f| self.shared.with(|s| s.agents.iter().find(|a| a.address == f).map(|a| (f.to_string(), if a.name.is_empty() { f.to_string() } else { a.name.clone() }))));
        let (who, heard) = match brain {
            Some(b) => ("the tower".to_string(), brain::heard(&b)),
            None => session().map_or(("a terminal".to_string(), vec![]), |(at, name)| (name, brain::heard(&at))),
        };
        let word = if by == "mac" || by.starts_with("phone:") {
            asks::Word::Tap
        } else if said.trim().is_empty() {
            asks::Word::Tower
        } else {
            asks::Word::Said { who, words: said.trim().into(), heard }
        };
        let word = match self.asks.meant(id, word, &crate::covered::wants_back) {
            Ok(word) => word,
            Err(why) => return Response::err(decisions::Refused::NotBack { id: id.to_string(), why }),
        };
        match self.take_back(id, &word) {
            Ok(v) => Response { ok: true, error: None, state: Some(v) },
            Err(e) => Response::err(e),
        }
    }

    fn dismiss_decision(&self, id: &str, shown: &[String]) -> Response {
        match self.decisions.dismiss_shown(id, shown, &self.asks) {
            Ok(v) => Response { ok: true, error: None, state: Some(v) },
            Err(e) => Response::err(e),
        }
    }

    /// `tower receipt`: the one line for a finished request. Shown and said
    /// when the user wants results (or follows its space); otherwise kept.
    fn receipt(&self, text: &str, agenda: Option<&str>, from: Option<&str>) -> Response {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if text.is_empty() {
            return Response::err("tower receipt [--agenda <id>] \"<one line: what was done>\"");
        }
        // Its request, when named: finished, and not receipted before.
        // (Without one, the brain says it is for a request of the user's.)
        let (id, spaces, asked) = match agenda.map(str::trim).filter(|a| !a.is_empty()) {
            Some(a) => {
                let r = self.agendas.request(&crate::agenda::Cmd { action: "receipt".into(), target: a.into(), ..Default::default() });
                if !r.ok {
                    return r;
                }
                let v = r.state.unwrap_or_default();
                let spaces: Vec<String> = v["spaces"].as_array().map(|a| a.iter().filter_map(|s| s.as_str().map(String::from)).collect()).unwrap_or_default();
                (v["agenda"].as_str().map(String::from), spaces, v["asked"].as_bool().unwrap_or(true))
            }
            None => (None, vec![], true),
        };
        // A space's own brain's receipt is that space's, when its request names none.
        let mut spaces = spaces;
        if spaces.is_empty()
            && let Some(own) = from.and_then(brains::name_at).and_then(|b| brains::space_of(&b))
        {
            spaces.push(own);
        }
        let level = crate::tell::level();
        let followed = spaces.iter().any(|s| crate::spaces::followed(s));
        let told = crate::tell::receipt_told(level, asked, followed);
        let entry = crate::history::Entry {
            kind: "receipt".into(),
            text: text.clone(),
            agenda: id.clone(),
            space: spaces.first().cloned(),
            record: !told,
            ..Default::default()
        };
        crate::history::later(move || crate::history::append(entry));
        if told {
            let spoken = text::speakable(&text, self.cfg.max_spoken_chars);
            if !spoken.is_empty() {
                // News the user asked to hear: after the bell, in its turn.
                self.mouth.receipt(spoken);
            }
        }
        eprintln!("[tell] receipt{} ({}): {text}", id.as_deref().map(|i| format!(" for {i}")).unwrap_or_default(), if told { "told" } else { "kept" });
        Response { ok: true, error: None, state: Some(serde_json::json!({ "told": told, "agenda": id, "spaces": spaces, "level": level.word() })) }
    }
}

/// An answer with where its task went in the agenda ledger.
fn with_agenda(mut v: serde_json::Value, r: Option<crate::agenda::Registered>) -> serde_json::Value {
    if let Some(r) = r {
        v["agenda"] = r.agenda.into();
        v["task"] = r.task.into();
        v["agenda_how"] = r.how.into();
    }
    v
}

fn ack_delay(cfg: &Config) -> Option<Duration> {
    (!cfg.ack.is_empty()).then(|| Duration::from_millis(cfg.ack_delay_ms))
}

/// The session `who` names for a relayed message from `me` in `space`: an
/// address (here, or `machine/t2`), or the whole name of a session in that
/// space. None: nobody it can be (`To do: …`), or `me` itself.
fn relay_target(space: Option<&str>, who: &str, me: &str) -> Option<String> {
    let who = who.trim();
    let address = |w: &str| w.starts_with('t') && w.len() > 1 && w[1..].chars().all(|c| c.is_ascii_alphanumeric());
    let there = who.split_once('/').is_some_and(|(m, a)| !m.is_empty() && address(a));
    let found = if there {
        crate::hc::get(who).and_then(|t| t["address"].as_str().map(String::from)).or_else(|| Some(who.to_string()))
    } else {
        // (`theme` looks like an address, and Herdr finds a terminal by its name too: only one of this space is meant by a name.)
        crate::hc::get(who).filter(|t| address(who) && t["address"] == who).map(|_| who.to_string()).or_else(|| named(&crate::hc::list_on(None).ok()?, &crate::hc::Row::whole, space, who))
    };
    found.filter(|a| a != me)
}

/// The address of the session called `who` in `space`, when it is one alone.
/// What it is called is in its whole record only (`whole`): a session of a
/// space has its name as a label. Its own name, letter for letter, not what it
/// is called for short nor its folder's: a line for the user ("To deploy: run
/// …") must not reach the session that happens to work in `deploy`.
fn named(rows: &[crate::hc::Row], whole: &dyn Fn(&crate::hc::Row) -> Option<serde_json::Value>, space: Option<&str>, who: &str) -> Option<String> {
    let mut fit = rows
        .iter()
        // (A plain program takes no message.)
        .filter(|r| r.live && r.status.is_some() && space.is_none_or(|s| r.space() == Some(s)))
        .filter(|r| whole(r).is_some_and(|t| crate::hc::name(&t) == Some(who)));
    let one = fit.next()?;
    if let Some(two) = fit.next() {
        eprintln!("[relay] {} and {} are both called {who}: the line to it goes to neither", one.address, two.address);
        return None;
    }
    Some(one.address.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_nobody_knows_may_have_a_session_in_it() {
        for (from, session) in [(None, false), (Some(crate::peers::PRESSED), false), (Some("t9"), true), (Some("tower-sandbox"), true)] {
            assert_eq!(by_a_session(from), session, "{from:?}");
        }
    }

    /// No PR known isn't no PR open: while the store can't be read, a merge card stays as it is.
    #[test]
    fn a_merge_card_stays_while_the_prs_cant_be_read() {
        let dir = std::env::temp_dir().join(format!("tower-merge-card-stays-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prs.json");
        let pr = crate::prs::Pr { repo: "acme/web".into(), number: 7, title: "Total on the cart".into(), state: "open".into(), base: "main".into(), space: Some("Shop".into()), waiting: true, ..Default::default() };
        let decisions = decisions::Decisions::new(state::Shared::new(state::State::new("off", "test", "test")));
        let cards = || decisions.open_merges().len();
        let whole = serde_json::json!({ "prs": [pr] }).to_string();
        std::fs::write(&file, &whole).unwrap();
        sync_merges(&decisions, &crate::prs::Prs::at(file.clone(), "/usr/bin/false".into()));
        assert_eq!(cards(), 1);
        std::fs::write(&file, &whole[..whole.len() / 2]).unwrap();
        let blind = crate::prs::Prs::at(file.clone(), "/usr/bin/false".into());
        sync_merges(&decisions, &blind);
        assert_eq!(cards(), 1, "still there");
        // It reads again, and the PR is gone from it: so is its card.
        std::fs::write(&file, "{}").unwrap();
        assert!(blind.read_again());
        sync_merges(&decisions, &blind);
        assert_eq!(cards(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A PR a session names while none is known, or none is taken in: it hears which file it is, and
    /// to say it again; not that GitHub knows no such PR. One that is known goes on.
    #[test]
    fn a_pr_named_while_none_is_taken_in_says_why() {
        let dir = std::env::temp_dir().join(format!("tower-pr-named-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("prs.json");
        std::fs::write(&file, "{").unwrap();
        let blind = crate::prs::Prs::at(file.clone(), "/usr/bin/false".into());
        for named in ["acme/web#7", "#7"] {
            let e = pr_key(&blind, named, Some("tw-named")).unwrap_err().to_string();
            assert!(e.contains("file of its PRs can't be read") && e.contains("say it again"), "{named}: {e}");
        }
        std::fs::write(&file, serde_json::json!({ "prs": [crate::prs::Pr { repo: "acme/web".into(), number: 7, state: "open".into(), ..Default::default() }] }).to_string()).unwrap();
        assert!(blind.read_again());
        blind.hold_new(Box::new(|| Some("the tower's file of its reviews can't be read".into())));
        assert_eq!(pr_key(&blind, "#7", None).unwrap(), "acme/web#7");
        let e = pr_key(&blind, "acme/web#8", None).unwrap_err().to_string();
        assert!(e.contains("takes in no new PR now, acme/web#8 neither: the tower's file of its reviews can't be read"), "{e}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `To menu: …` from a session of a space reaches the one called so
    /// there: its name is a label, which no row of `hc ls` has.
    #[test]
    fn a_line_to_a_session_finds_it_by_its_name_in_its_space() {
        use serde_json::json;
        let mut rows = [("t1", "Shop / shop-menu"), ("t2", "Docs / menu"), ("t3", "Shop / prices"), ("t4", ""), ("t5", "Office / menu"), ("t6", "Shop / prices")].map(|(a, w)| crate::hc::row(json!({ "address": a, "agent": "claude-code", "cwd": "/w/deploy", "state": "live", "status": "idle", "where": w })));
        // (A shell in its tab: no session.)
        rows[5].status = None;
        let whole = |r: &crate::hc::Row| {
            let label = r.place.split(" / ").nth(1)?;
            Some(json!({ "address": r.address, "cwd": "/w/deploy", "labels": { "where": r.place, "tower.name": label } }))
        };
        let to = |space: Option<&str>, who: &str| named(&rows, &whole, space, who);
        for (who, address) in [("shop-menu", Some("t1")), ("menu", None), ("deploy", None), ("prices", Some("t3")), ("Prices", None), ("To do", None), ("t2", None)] {
            assert_eq!(to(Some("Shop"), who).as_deref(), address, "{who}");
        }
        assert_eq!(to(Some("Docs"), "menu").as_deref(), Some("t2"), "each space has its own");
        assert_eq!(to(None, "menu"), None, "two are called so: neither is guessed");
        assert_eq!(named(&rows, &|_| None, Some("Shop"), "prices"), None, "Herdr doesn't answer");
    }

    /// The PRs a revision may give a prediction late: those of its space
    /// that took none, open or merged. Not one closed unmerged, one another
    /// prediction has, one still being scored, or another space's.
    #[test]
    fn a_late_link_is_offered_the_spaces_prs_that_took_no_prediction() {
        let pr = |n: u64, space: &str, state: &str, planned: Option<&str>, scored: bool| crate::prs::Pr {
            repo: "acme/web".into(),
            number: n,
            title: format!("PR {n}"),
            base: "dev".into(),
            state: state.into(),
            space: Some(space.into()),
            score: scored.then(|| crate::prscore::Score { planned: planned.map(String::from), ..Default::default() }),
            ..Default::default()
        };
        let prs = [
            pr(1, "caption-lanes", "open", None, true),
            pr(2, "Caption-Lanes", "merged", None, true),
            pr(3, "caption-lanes", "closed", None, true),
            pr(4, "caption-lanes", "open", Some("p1#1"), true),
            pr(5, "caption-lanes", "open", None, false),
            pr(6, "elsewhere", "open", None, true),
        ];
        let got = unmatched_of(&prs, "caption-lanes");
        assert_eq!(got.iter().map(|u| u.key.as_str()).collect::<Vec<_>>(), ["acme/web#1", "acme/web#2"]);
        assert_eq!((got[1].space.as_str(), got[1].repo.as_str(), got[1].base.as_str(), got[1].title.as_str()), ("caption-lanes", "acme/web", "dev", "PR 2"));
    }
}
