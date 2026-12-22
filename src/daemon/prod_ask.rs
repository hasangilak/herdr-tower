//! Asks the sessions of what is on dev for what prod still needs of it
//! (`crate::prod_ask` has the rules): one note a session, through the send
//! queue, so never into a turn. No session is opened or woken for it.
//!
//! It waits, and looks again at the release track's next round, while the
//! user talks with that session or stopped its turn, while its space is muted
//! or the user stopped its driving, while the account it runs on is near its
//! usage limit, and while another bug waits for the place of its bug space.
//! Whether the tower drives has no say: this is no step of work.

use super::sendq::Fresh;
use crate::prod_ask::{self as ask, KEY, Place};
use crate::prs::{Pr, Prs};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// What the asking needs of the daemon.
pub trait Hands: Send + Sync {
    /// `[prs] evidence_for_prod`, as the file says now.
    fn on(&self) -> bool;
    /// The release tracks, by space, as the state has them.
    fn releases(&self) -> Value;
    /// The session of `pr` is there.
    fn live(&self, pr: &Pr) -> bool;
    /// It is gone: Herdr says so (not answering is no answer).
    fn ended(&self, pr: &Pr) -> bool;
    /// Its space is closed.
    fn closed(&self, pr: &Pr) -> bool;
    /// Why it isn't asked just now.
    fn holds(&self, pr: &Pr, now: u64) -> Option<String>;
    /// The account that session runs on is near its usage limit, or can't be read.
    fn near(&self, session: &str, now: u64) -> Option<String>;
    /// A note of this kind waits for that session already.
    fn waits(&self, session: &str) -> bool;
    fn queue(&self, session: &str, text: &str, key: &str) -> anyhow::Result<()>;
}

#[derive(Clone)]
pub struct ProdAsk {
    prs: Prs,
    hands: Arc<dyn Hands>,
}

/// Where `pr` is, from the release tracks.
pub fn place(releases: &Value, pr: &Pr) -> Place {
    let mut at = Place { on_dev: super::on_dev(releases, pr), ships: false, going: false, released: false, broken: false };
    let same = |r: &&Value| r["repo"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(&pr.repo));
    for r in releases.as_object().into_iter().flat_map(|m| m.values()).flat_map(|t| t["repos"].as_array().into_iter().flatten()).filter(same) {
        at.ships |= r["ships"].as_bool().unwrap_or(false);
        at.broken |= !r["held"].is_null();
        at.released |= r["changes"].as_array().into_iter().flatten().any(|c| c["number"].as_u64() == Some(pr.number) && c["stage"] == "released");
        at.going |= r["releases"].as_array().into_iter().flatten().any(|x| x["state"] == "open" && x["carried"].as_array().into_iter().flatten().any(|n| n.as_u64() == Some(pr.number)));
    }
    at
}

/// `pr` in the release tracks: whether GitHub says that dev's latest deploy
/// hasn't got it, and when that was done if it has.
fn on_track(releases: &Value, pr: &Pr) -> (bool, Option<u64>) {
    let tracks = releases.as_object().into_iter().flat_map(|m| m.values()).flat_map(|t| t["repos"].as_array().into_iter().flatten());
    let its = tracks.filter(|r| r["repo"].as_str().is_some_and(|x| x.eq_ignore_ascii_case(&pr.repo)));
    let c = its.flat_map(|r| r["changes"].as_array().into_iter().flatten()).find(|c| c["number"].as_u64() == Some(pr.number));
    c.map_or((false, None), |c| (c["not_on_dev"] == true, c["deployed_ms"].as_u64()))
}

/// `ask::on_dev_since`, from the release tracks as the round begun at `now` made them.
pub fn on_dev_since(releases: &Value, pr: &mut Pr, now: u64) -> bool {
    let (absent, deploy) = on_track(releases, pr);
    ask::on_dev_since(pr, absent, deploy, now)
}

/// What a session is told that looked on dev while what is deployed there hasn't got its change.
pub fn too_early(releases: &Value, pr: &Pr) -> Option<String> {
    let look = ask::look(pr).filter(|c| c.passed())?;
    let before = on_track(releases, pr).0 && pr.for_prod.as_ref().is_some_and(|f| f.dev_ms == 0);
    before.then(|| format!("The tower sees no deploy of dev with {} yet. If you looked before it was there, look again once it is and report again: tower validate {} {} {} --evidence \"\u{2026}\"", pr.key(), pr.key(), ask::LOOK, look.status))
}

/// A bug space stays open for `pr` a while: its session is asked, or was
/// (`ask::settling`). Not while another bug waits for its place (`line`: the
/// bugs' line, `findings::line_view`).
pub fn settling(on: bool, line: &Value, releases: &Value, pr: &Pr, now: u64) -> bool {
    on && !crate::findings::place_wanted(line) && ask::settling(pr, now) && {
        let at = place(releases, pr);
        at.ships && !at.released
    }
}

impl ProdAsk {
    pub fn new(prs: Prs, hands: Arc<dyn Hands>) -> ProdAsk {
        ProdAsk { prs, hands }
    }

    /// Switched on.
    pub fn on(&self) -> bool {
        self.hands.on()
    }

    /// Its session has ended (the card: nobody can bring it any more).
    pub fn ended(&self, pr: &Pr) -> bool {
        self.hands.ended(pr)
    }

    /// Its space is closed (the card: it wasn't asked before that).
    pub fn closed(&self, pr: &Pr) -> bool {
        self.hands.closed(pr)
    }

    /// The PRs of `session` (each session's, with none given) that `key`'s note asks about now.
    fn asked_by(&self, key: &str, session: Option<&str>, now: u64) -> BTreeMap<String, Vec<Pr>> {
        let (all, releases) = (self.prs.list(), self.hands.releases());
        // One taken back since isn't on dev any more.
        let undone = |p: &Pr| all.iter().any(|x| x.state == "merged" && x.repo == p.repo && x.number != p.number && crate::dev_health::reverts(&p.key(), x));
        let mut out: BTreeMap<String, Vec<Pr>> = BTreeMap::new();
        for p in all.iter().filter(|p| p.state == "merged" && session.is_none_or(|s| s == p.session)) {
            if ask::asks(p, key, &place(&releases, p), now) && !undone(p) {
                out.entry(p.session.clone()).or_default().push(p.clone());
            }
        }
        out
    }

    /// One look: a note is queued for each session with something to ask.
    pub fn look(&self, now: u64) {
        if !self.hands.on() {
            return;
        }
        // (No note has this key: only what nobody was asked yet.)
        let due = self.asked_by("", None, now);
        for (session, prs) in due {
            // What is due by the time it goes in is in it anyway (`fresh`).
            if self.hands.waits(&session) || self.hands.near(&session, now).is_some() || !self.hands.live(&prs[0]) || prs.iter().any(|p| self.hands.holds(p, now).is_some()) {
                continue;
            }
            // Each note its own key: what one does with its PRs is no other's business.
            let key = format!("{KEY}{session}:{now}");
            // Asked from now on: one the user takes out of the queue isn't put there again.
            let keys: Vec<String> = prs.iter().map(Pr::key).collect();
            self.prs.asked_for_prod(&keys, &key, now);
            match self.hands.queue(&session, &text(&prs), &key) {
                Ok(()) => eprintln!("[releases] {session} is asked what prod needs of {}", keys.join(", ")),
                Err(e) => {
                    self.prs.asked_for_prod(&keys, &key, 0);
                    eprintln!("[releases] {session} couldn't be asked what prod needs of {}: {e:#}", keys.join(", "));
                }
            }
        }
    }

    /// The note as it goes in: what is due by now, all in one, asked from this
    /// moment. Nothing any more, or not now: it doesn't go in, and what it was
    /// queued for wasn't asked (a later look asks for what is due then).
    pub fn fresh(&self, key: &str, session: &str, now: u64) -> Fresh {
        let prs = self.asked_by(key, Some(session), now).remove(session).unwrap_or_default();
        let keys: Vec<String> = prs.iter().map(Pr::key).collect();
        // Queued for these too, which are on prod by now, say, or answered.
        let over: Vec<String> = self.prs.list().iter().filter(|p| ask::asked_in(p) == Some(key) && !keys.contains(&p.key())).map(Pr::key).collect();
        self.prs.asked_for_prod(&over, key, 0);
        let hold = if !self.hands.on() { Some("it is switched off".to_string()) } else { self.hands.near(session, now).or_else(|| prs.iter().find_map(|p| self.hands.holds(p, now))) };
        if let Some(why) = hold {
            self.prs.asked_for_prod(&keys, key, 0);
            return Fresh::Drop(why);
        }
        if prs.is_empty() {
            return Fresh::Drop("nothing is missing any more".into());
        }
        self.prs.asked_for_prod(&keys, key, now);
        Fresh::Text(text(&prs))
    }
}

fn text(prs: &[Pr]) -> String {
    ask::note(&prs.iter().collect::<Vec<_>>(), &crate::config::tower_bin().display().to_string())
}

/// The daemon's hands.
pub struct Live {
    pub sendq: super::sendq::SendQueue,
    pub shared: super::state::Shared,
    /// Since when the daemon knows whose prompts are whose (`typed::talking`).
    pub since_ms: u64,
}

impl Hands for Live {
    fn on(&self) -> bool {
        // (Tests never read the user's config, nor ask on it.)
        !cfg!(test) && crate::config::Config::live().prs.asks_for_prod()
    }

    fn releases(&self) -> Value {
        self.shared.with(|s| s.releases.clone())
    }

    fn live(&self, pr: &Pr) -> bool {
        super::live_session(pr).is_some()
    }

    fn ended(&self, pr: &Pr) -> bool {
        match crate::hc::lookup(&pr.session) {
            crate::hc::Lookup::Found(t) => t["state"] != "live",
            crate::hc::Lookup::Gone => true,
            crate::hc::Lookup::Unreachable(_) => false,
        }
    }

    fn closed(&self, pr: &Pr) -> bool {
        closed(&crate::spaces::load(), pr.space.as_deref().unwrap_or("")).is_some()
    }

    fn holds(&self, pr: &Pr, now: u64) -> Option<String> {
        let (s, space) = (crate::spaces::load(), pr.space.as_deref().unwrap_or(""));
        let line = self.shared.with(|s| s.missions["findings"].clone());
        space_holds(&s, space).or_else(|| gives_way(&line, &crate::findings::load_from(&crate::findings::path()), space)).or_else(|| {
            let user = super::typed::talking(&pr.session, now, crate::drive::TALK_MS, self.since_ms);
            (user || super::drive::stopped(&pr.session, 0)).then(|| "the user is at it there".into())
        })
    }

    fn near(&self, session: &str, now: u64) -> Option<String> {
        let (accounts, its) = self.shared.with(|s| (s.accounts.clone(), s.agents.iter().find(|a| a.address == session).and_then(|a| a.account.clone())));
        near(accounts, its.as_deref(), crate::config::Config::live().drive.usage_stop, now)
    }

    fn waits(&self, session: &str) -> bool {
        self.sendq.waits(session, KEY)
    }

    fn queue(&self, session: &str, text: &str, key: &str) -> anyhow::Result<()> {
        self.sendq.add_keyed_note(session, text, key).map(|_| ())
    }
}

/// Why nothing is asked on the account `its` (not known which: any) just now.
/// (Only that one: a day later nobody is asked any more, and another account may be out for days.)
fn near(mut accounts: Value, its: Option<&str>, stop: f64, now: u64) -> Option<String> {
    if let (Some(its), Some(list)) = (its, accounts["list"].as_array_mut()) {
        list.retain(|a| a["name"] == its);
    }
    super::drive::near(&accounts, stop, now)
}

/// The name of `space`, if it is closed.
fn closed(s: &crate::spaces::Spaces, space: &str) -> Option<String> {
    let (name, m) = crate::missions::of(s, space)?;
    (m.state == crate::missions::State::Closed || m.archived_ms.is_some() || m.closing_ms.is_some()).then(|| name.to_string())
}

/// A bug space whose place another bug waits for (`line`) closes without having been asked.
fn gives_way(line: &Value, book: &crate::findings::Book, space: &str) -> Option<String> {
    (crate::findings::place_wanted(line) && crate::findings::is_bug_space(book, space)).then(|| format!("another bug waits for the place of \"{space}\""))
}

/// Why nobody in `space` is asked anything just now.
fn space_holds(s: &crate::spaces::Spaces, space: &str) -> Option<String> {
    if crate::spaces::muted_in(s, space) {
        return Some(format!("\"{space}\" is muted"));
    }
    if let Some(name) = closed(s, space) {
        return Some(format!("\"{name}\" is closed"));
    }
    let (name, m) = crate::missions::of(s, space)?;
    m.drive.stopped.is_some().then(|| format!("the user stopped \"{name}\""))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::into_dev::OnDev;
    use crate::prod_ask::tests::unseen;
    use serde_json::json;
    use std::sync::Mutex;

    pub const NOW: u64 = 1_000_000 + 60_000;

    #[derive(Default)]
    pub struct Fake {
        pub on: Mutex<bool>,
        tracks: Mutex<Value>,
        pub gone: Mutex<Vec<String>>,
        held: Mutex<Vec<u64>>,
        pub shut: Mutex<Vec<u64>>,
        near: Mutex<bool>,
        waiting: Mutex<Vec<(String, String, String)>>,
        deaf: Mutex<bool>,
    }

    impl Hands for Fake {
        fn on(&self) -> bool {
            *self.on.lock().unwrap()
        }
        fn releases(&self) -> Value {
            self.tracks.lock().unwrap().clone()
        }
        fn live(&self, pr: &Pr) -> bool {
            !self.gone.lock().unwrap().contains(&pr.session)
        }
        fn ended(&self, pr: &Pr) -> bool {
            !self.live(pr)
        }
        fn closed(&self, pr: &Pr) -> bool {
            self.shut.lock().unwrap().contains(&pr.number)
        }
        fn holds(&self, pr: &Pr, _: u64) -> Option<String> {
            self.held.lock().unwrap().contains(&pr.number).then(|| "the user is at it there".into())
        }
        fn near(&self, _: &str, _: u64) -> Option<String> {
            self.near.lock().unwrap().then(|| "the a account is at 95 %".into())
        }
        fn waits(&self, session: &str) -> bool {
            self.waiting.lock().unwrap().iter().any(|(s, ..)| s == session)
        }
        fn queue(&self, session: &str, text: &str, key: &str) -> anyhow::Result<()> {
            if *self.deaf.lock().unwrap() {
                anyhow::bail!("can't reach it");
            }
            self.waiting.lock().unwrap().push((session.into(), text.into(), key.into()));
            Ok(())
        }
    }

    fn track(changes: &[(u64, &str)]) -> Value {
        json!({ "Shop": { "repos": [{ "repo": "o/shop", "ships": true, "deployed": { "sha": "x" }, "changes": changes.iter().map(|(n, s)| json!({ "number": n, "stage": s })).collect::<Vec<_>>(), "releases": [] }] } })
    }

    pub fn shop(name: &str, prs: &[Pr]) -> (ProdAsk, Arc<Fake>, Prs) {
        let dir = std::env::temp_dir().join(format!("tower-prod-ask-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let store = Prs::at(dir.join("prs.json"), "/usr/bin/false".into());
        prs.iter().for_each(|p| store.insert_for_test(p.clone()));
        let hands = Arc::new(Fake { on: Mutex::new(true), tracks: Mutex::new(track(&prs.iter().map(|p| (p.number, "deployed")).collect::<Vec<_>>())), ..Default::default() });
        (ProdAsk::new(store.clone(), hands.clone()), hands, store)
    }

    fn asked(store: &Prs, n: u64) -> bool {
        store.get(&format!("o/shop#{n}")).unwrap().for_prod.is_some_and(|f| f.asked_ms > 0)
    }

    /// Two changes of one session in one note, a third session's in its own; asked once, whatever comes after.
    #[test]
    fn each_session_is_asked_once_for_all_its_changes() {
        let (ask, hands, store) = shop("once", &[unseen(1), unseen(2), Pr { session: "t2".into(), ..unseen(3) }]);
        ask.look(NOW);
        let sent = hands.waiting.lock().unwrap().clone();
        assert_eq!(sent.iter().map(|(s, ..)| s.as_str()).collect::<Vec<_>>(), ["t1", "t2"]);
        assert!(sent[0].1.contains("#1 (o/shop), PR #2 (o/shop)") && !sent[0].1.contains("#3") && sent[1].1.contains("#3"), "{sent:?}");
        // While it waits a fourth change lands: it goes in with the note there is, not with another.
        store.insert_for_test(unseen(4));
        *hands.tracks.lock().unwrap() = track(&[(1, "deployed"), (2, "deployed"), (3, "deployed"), (4, "deployed")]);
        ask.look(NOW + 90_000);
        assert_eq!(hands.waiting.lock().unwrap().len(), 2);
        let Fresh::Text(text) = ask.fresh(&sent[0].2, "t1", NOW + 100_000) else { panic!("it goes in") };
        assert!(["#1 ", "#2 ", "#4 "].iter().all(|n| text.contains(n)) && !text.contains("#3 "), "{text}");
        // The send failed and is tried again: the same note.
        assert_eq!(ask.fresh(&sent[0].2, "t1", NOW + 101_000), Fresh::Text(text));
        // It went in. Nothing asks again: not the next look, nor a daemon that starts anew.
        hands.waiting.lock().unwrap().clear();
        ask.look(NOW + 200_000);
        ProdAsk::new(store.clone(), hands.clone()).look(NOW + 300_000);
        assert!(hands.waiting.lock().unwrap().is_empty() && (1..=4).all(|n| asked(&store, n)));
        // Nor after a look at GitHub, which knows nothing of that.
        store.insert_for_test(unseen(1));
        assert!(asked(&store, 1));
        ask.look(NOW + 350_000);
        // Nor does a release that has them all by then.
        hands.tracks.lock().unwrap()["Shop"]["repos"][0]["releases"] = json!([{ "state": "open", "carried": [1, 2, 3, 4] }]);
        ask.look(NOW + 400_000);
        assert!(hands.waiting.lock().unwrap().is_empty());
    }

    /// Each guard alone: nobody is asked, and it is made up for when that is over.
    #[test]
    fn it_waits_while_it_would_be_in_the_way() {
        let (ask, hands, store) = shop("guards", &[unseen(1)]);
        let quiet = |why: &str| {
            ask.look(NOW);
            assert!(hands.waiting.lock().unwrap().is_empty() && !asked(&store, 1), "{why}");
        };
        *hands.on.lock().unwrap() = false;
        quiet("switched off");
        *hands.on.lock().unwrap() = true;
        *hands.near.lock().unwrap() = true;
        quiet("near a usage limit");
        *hands.near.lock().unwrap() = false;
        hands.held.lock().unwrap().push(1);
        quiet("the user is there");
        hands.held.lock().unwrap().clear();
        hands.gone.lock().unwrap().push("t1".into());
        quiet("its session has ended: none is opened for it");
        assert!(ask.ended(&unseen(1)));
        hands.gone.lock().unwrap().clear();
        *hands.deaf.lock().unwrap() = true;
        quiet("the queue didn't take it");
        *hands.deaf.lock().unwrap() = false;
        // A PR that takes it back is merged: dev hasn't got it any more.
        store.insert_for_test(Pr { repo: "o/shop".into(), number: 9, title: "Revert \"change 1\"".into(), head: "revert-1-feat".into(), base: "dev".into(), state: "merged".into(), merged_ms: Some(NOW), session: String::new(), ..Default::default() });
        quiet("it was reverted");
        store.insert_for_test(Pr { repo: "o/shop".into(), number: 9, title: "Another change".into(), head: "feat".into(), base: "dev".into(), state: "merged".into(), merged_ms: Some(NOW), session: String::new(), ..Default::default() });
        ask.look(NOW);
        assert_eq!(hands.waiting.lock().unwrap().len(), 1);
    }

    /// Between queueing and going in things move on: it says what is so then.
    #[test]
    fn as_it_goes_in_it_is_looked_at_again() {
        let (ask, hands, store) = shop("fresh", &[unseen(1)]);
        ask.look(NOW);
        let key = hands.waiting.lock().unwrap().pop().unwrap().2;
        // The user is there now, or it was switched off: not sent, and asked at a later look.
        hands.held.lock().unwrap().push(1);
        assert!(matches!(ask.fresh(&key, "t1", NOW), Fresh::Drop(_)) && !asked(&store, 1));
        hands.held.lock().unwrap().clear();
        ask.look(NOW + 1);
        let key = hands.waiting.lock().unwrap().pop().unwrap().2;
        *hands.on.lock().unwrap() = false;
        assert!(matches!(ask.fresh(&key, "t1", NOW), Fresh::Drop(_)) && !asked(&store, 1));
        *hands.on.lock().unwrap() = true;
        // Its account is full by now.
        ask.look(NOW + 1);
        let key = hands.waiting.lock().unwrap().pop().unwrap().2;
        *hands.near.lock().unwrap() = true;
        assert!(matches!(ask.fresh(&key, "t1", NOW), Fresh::Drop(_)) && !asked(&store, 1));
        *hands.near.lock().unwrap() = false;
        // Dev broke, or prod got it, while the note waited: it isn't asked, and the card doesn't say it was.
        for (over, why) in [(json!({ "since_ms": 1, "why": "x" }), "dev is broken"), (json!(null), "on prod")] {
            ask.look(NOW + 2);
            let key = hands.waiting.lock().unwrap().pop().unwrap().2;
            let was = hands.tracks.lock().unwrap().clone();
            {
                let mut t = hands.tracks.lock().unwrap();
                if over.is_null() { t["Shop"]["repos"][0]["changes"][0]["stage"] = json!("released") } else { t["Shop"]["repos"][0]["held"] = over }
            }
            assert!(matches!(ask.fresh(&key, "t1", NOW + 2), Fresh::Drop(_)) && !asked(&store, 1), "{why}");
            *hands.tracks.lock().unwrap() = was;
        }
        // It reported by itself meanwhile, by the same way as anybody would.
        ask.look(NOW + 2);
        let key = hands.waiting.lock().unwrap().pop().unwrap().2;
        let p = store.report_check("o/shop#1", "dev", "passed", "the list shows 3 rows", "t1").unwrap();
        assert!(crate::to_prod::missing(&p).is_empty(), "{:?}", crate::to_prod::missing(&p));
        assert!(matches!(ask.fresh(&key, "t1", NOW + 3), Fresh::Drop(_)));
    }

    #[test]
    fn where_a_change_is_comes_from_the_release_track() {
        let p = unseen(1);
        let of = |v: Value| place(&v, &p);
        assert_eq!(of(track(&[(1, "deployed")])), crate::prod_ask::tests::PLACE);
        assert_eq!(of(track(&[(1, "merged")])).on_dev, OnDev::NotYet);
        assert!(of(track(&[(1, "released")])).released);
        // One of another repo with its number, or no track at all: nothing is known of it.
        let mut other = track(&[(1, "deployed")]);
        other["Shop"]["repos"][0]["repo"] = json!("o/other");
        for v in [other, Value::Null] {
            assert_eq!(of(v), Place { on_dev: OnDev::Unknown, ships: false, going: false, released: false, broken: false });
        }
        let mut t = track(&[(1, "deployed")]);
        t["Shop"]["repos"][0]["held"] = json!({ "since_ms": 1, "why": "x" });
        t["Shop"]["repos"][0]["releases"] = json!([{ "state": "open", "carried": [1] }]);
        assert!(of(t.clone()).broken && of(t).going);
        // A bug space waits for it only where there is a prod to go to, switched on, and not for ever.
        let on = track(&[(1, "deployed")]);
        let free = json!({ "room_full": null, "queued": [{ "id": "f2" }] });
        assert!(settling(true, &free, &on, &p, NOW) && !settling(false, &free, &on, &p, NOW) && !settling(true, &free, &Value::Null, &p, NOW));
        assert!(!settling(true, &free, &track(&[(1, "released")]), &p, NOW) && !settling(true, &free, &on, &p, NOW + ask::STAYS_MS));
        // Another bug waits for its place: it closes at once, and its session isn't asked any more. Another space's is.
        let full = json!({ "room_full": "4 bug spaces at work, at most 4 at once", "queued": [{ "id": "f2" }] });
        assert!(!settling(true, &full, &on, &p, NOW));
        let book = crate::findings::Book { findings: vec![crate::findings::Finding { id: "f1".into(), state: "spun-out".into(), spun_to: "Shop \u{203a} bug-cart".into(), ..Default::default() }], ..Default::default() };
        assert!(gives_way(&full, &book, "Shop \u{203a} bug-cart").unwrap().contains("another bug waits"));
        assert_eq!((gives_way(&full, &book, "Shop"), gives_way(&free, &book, "Shop \u{203a} bug-cart")), (None, None));
    }

    /// The first deploy seen with it is kept, and its session is told when it looked too soon.
    #[test]
    fn since_when_dev_has_it_comes_from_the_release_track() {
        let at = |stage: &str, deployed: Option<u64>| {
            let mut t = track(&[(2, "deployed"), (1, stage)]);
            t["Shop"]["repos"][0]["changes"][0]["deployed_ms"] = json!(7);
            t["Shop"]["repos"][0]["changes"][1]["deployed_ms"] = json!(deployed);
            t["Shop"]["repos"][0]["changes"][1]["not_on_dev"] = json!(stage == "merged");
            t
        };
        let since = |p: &Pr| p.for_prod.as_ref().map_or(0, |f| f.dev_ms);
        let mut p = unseen(1);
        assert!(!on_dev_since(&at("merged", None), &mut p, NOW) && since(&p) == 0);
        ask::report(&mut p, "passed", "the list shows 3 rows", "t1", NOW).unwrap();
        let said = too_early(&at("merged", None), &p).unwrap();
        assert!(said.contains("no deploy of dev with o/shop#1 yet") && said.contains("tower validate o/shop#1 dev passed"), "{said}");
        assert_eq!(too_early(&Value::Null, &p), None, "it sees no deploys at all");
        // Nor is anything claimed when GitHub couldn't say whether dev has it, or no track lists it.
        for unsure in [track(&[(1, "merged")]), track(&[(2, "deployed")]), Value::Null] {
            assert!(too_early(&unsure, &p).is_none() && !on_dev_since(&unsure, &mut p, NOW + 1) && ask::seen(&p), "{unsure}");
        }
        assert!(on_dev_since(&at("merged", None), &mut p, NOW + 1) && ask::early(&p));
        assert!(on_dev_since(&at("deployed", Some(NOW + 5)), &mut p, NOW + 5) && since(&p) == NOW + 5 && ask::early(&p));
        assert!(!on_dev_since(&at("deployed", Some(NOW + 500)), &mut p, NOW + 500) && since(&p) == NOW + 5);
        ask::report(&mut p, "passed", "the list shows 3 rows", "t1", NOW + 6).unwrap();
        assert_eq!(too_early(&at("deployed", Some(NOW + 500)), &p), None);
        assert_eq!(too_early(&at("merged", None), &p), None, "dev had it before, and an older commit is deployed there now");
        assert!(!on_dev_since(&at("deployed", Some(NOW + 500)), &mut p, NOW + 500) && ask::seen(&p));
        // The same number in another repo is another change.
        let mut other = Pr { repo: "o/other".into(), ..unseen(1) };
        assert!(!on_dev_since(&at("deployed", Some(NOW)), &mut other, NOW));
    }

    #[test]
    fn only_the_account_it_runs_on_counts() {
        let accounts = json!({ "list": [{ "name": "a", "seven_day": { "used": 95.0 } }, { "name": "b", "seven_day": { "used": 12.0 } }] });
        let of = |its: Option<&str>| near(accounts.clone(), its, 90.0, NOW).is_some();
        assert!(of(Some("a")) && !of(Some("b")));
        assert!(of(None) && of(Some("gone")), "not known which, or how full: it waits");
    }

    /// Who may say what was seen on dev: whoever could have looked. Not a tower that is asked how it stands.
    #[test]
    fn only_its_session_or_reviewer_says_what_was_seen_on_dev() {
        use crate::peers::Caller;
        let mut p = unseen(1);
        p.review.as_mut().unwrap().reviewer = "t9".into();
        let (_, _, store) = shop("who", &[p]);
        let who = |from: Option<&str>| match from {
            Some("t40") => Caller::Brain("tower-shop".into()),
            Some("t41") => Caller::Note("tower-shop".into()),
            Some("t50") => Caller::User,
            Some(a) => Caller::Session(a.into()),
            None => Caller::Unknown,
        };
        let report = |status: &str, from: Option<&str>| super::super::validate(&store, "o/shop#1", "dev", status, "the list shows 3 rows", from, &who).map(|v| v["dev"]["status"].clone());
        for from in [Some("t5"), Some("t40"), Some("t41"), None] {
            for status in ["passed", "failed", "not-run"] {
                let e = report(status, from).unwrap_err().to_string();
                assert!(e.contains("only the session of o/shop#1 (t1) or its reviewer (t9) says what was seen of it on dev"), "{from:?} {status}: {e}");
            }
        }
        let p = store.get("o/shop#1").unwrap();
        assert!(p.for_prod.is_none() && p.follow.is_none(), "nothing was kept of it, and nobody is sent to repair");
        for from in ["t1", "t9", "t50"] {
            assert_eq!(report("passed", Some(from)).unwrap(), "passed", "{from}");
        }
        // Seen broken, and handed to the space's tower: that tower, or whom it gave it to, says how it ended.
        report("failed", Some("t1")).unwrap();
        assert!(report("passed", Some("t40")).is_err());
        store.change("o/shop#1", |p| {
            p.follow.as_mut().unwrap().state = "handed".into();
            true
        });
        for from in ["t40", "t5"] {
            assert_eq!(report("passed", Some(from)).unwrap(), "passed", "{from}");
        }
    }

    #[test]
    fn a_space_the_user_has_put_aside_is_left_alone() {
        let mut s = crate::spaces::Spaces::default();
        s.missions.insert("Shop".into(), Default::default());
        assert_eq!((space_holds(&s, "Shop"), closed(&s, "Shop"), closed(&s, "")), (None, None, None));
        s.mute.insert("shop".into());
        assert!(space_holds(&s, "Shop").unwrap().contains("muted"));
        s.mute.clear();
        s.missions.get_mut("Shop").unwrap().drive.stopped = Some(Default::default());
        assert!(space_holds(&s, "Shop").unwrap().contains("stopped"));
        s.missions.get_mut("Shop").unwrap().drive.stopped = None;
        for over in 0..3 {
            let mut s = s.clone();
            let m = s.missions.get_mut("Shop").unwrap();
            match over {
                0 => m.archived_ms = Some(1),
                1 => m.closing_ms = Some(1),
                _ => m.state = crate::missions::State::Closed,
            }
            assert!(space_holds(&s, "Shop").unwrap().contains("closed") && closed(&s, "shop").is_some());
        }
    }
}
