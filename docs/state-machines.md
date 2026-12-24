# State machines for the tower daemon (design)

Status: **implemented** on `tower-sm-impl` (see "As built" at the end for
where the code differs from this design). The sections below are the design
as proposed; the tables still describe the moves the code makes.

## Why

States are strings today, set and compared in many places:

| Entity | Where | Strings |
|---|---|---|
| Session status (Herdr) | `hc::status_word`, `daemon/watch.rs`, `asks.rs`, `sendq.rs` | `idle` `working` `blocked` `done` `error`, `""` (no status yet), plus the radar's own `gone` `exited` |
| Session state (hooks) | `daemon/sessions.rs` | `idle` `working` `waiting` `done` `ended` |
| Question set | `daemon/asks.rs`, `orb/panel/questions.rs`, Android `QuestionModel.kt` | status `open` `answering` `answered` `failed` `queued`; decision `None` `auto` `escalate` |
| Queued instruction | `daemon/sendq.rs` | no status field: derived from `parked`, `sending_ms`, `start`, `after`, plus `Delivered{taken, finished}`; park reasons `gone` `replaced` `after-cancelled` `start-failed` |
| Job | `history.rs` (folded from `history.jsonl`), `watch.rs`, `book.rs`, `main.rs` | `working` `blocked` `done` `failed` `error` `exited`, and `idle` (see below) |

What goes wrong with loose strings, seen in practice or in the code:

- **The same session has two vocabularies.** Herdr says `blocked` and the
  radar says `gone`, while the hooks say `waiting` and `ended`. Nothing maps one to the other.
- **A set's state is split across two fields**, `status` and `decision`, and
  each writer only checks the combinations it knows. For example, `escalate()` resets
  `failed`/`answering` to `open`, but `upsert()` keeps `answering`/`answered`
  only when the id is unchanged.
- **The outside world changes a state with nobody in the daemon making the transition.**
  - A dialog answered in the terminal.
  - A session that ends.
  - A set re-read under a new id.

  Each of these had its own ad-hoc fix: `close_where` from the radar, and
  today's `replaces` and "already answered".
- **Jobs record the session status raw.** `fire_watch` writes `idle` while
  `reconcile` maps `idle` to `done`. So the same finish can be `idle` or `done` in
  the history, depending on whether the daemon was up when it happened.

## Principles

1. **One enum per entity, one function per transition table.** Write
   `fn next(self, ev: Event) -> Result<State, Refused>`. Callers send events and
   never assign a state directly. A refused transition is a value the caller
   handles, not a silent no-op.
2. **Keep the wire format.** Use `#[serde(rename_all = "kebab-case")]` so that
   `state.json`, the phone API and the Android app see the same strings as
   today (`open`, `answering`, ...). Unknown strings read from disk or older
   clients map to a safe default; nothing panics.
3. **Herdr is the source of truth for anything outside the daemon.** On
   restart, and whenever a session's facts disagree with the stored state,
   the state is derived again from Herdr (screen, status, turn count,
   `created_ms`). Stored state only adds what Herdr can't say: decisions,
   what was promised, and what is owed.
4. **Every entity is tied to one terminal.** It stores the session's address and that
   terminal's `created_ms`. An address that comes back for another terminal is
   a different session (the queue and the watches already do this; question
   sets don't).
5. **Externally resolved is a state, not an error.** Answered elsewhere, gone
   and replaced each end a machine on purpose, and a late action on the old
   state gets a clear outcome, not "it failed".

---

## 1. Session status

Two sources feed it today: Herdr's status word, read by the radar from
`hc events` and `hc ls`, and the agent's hooks (`sessions.rs`). Both stay,
behind one type.

```rust
/// What a session is doing, as the tower understands it.
pub enum SessionStatus {
    /// Live, but no status reported yet (starting, or a first-run trust question).
    Starting,
    Idle,
    Working,
    /// Waiting on a person: a dialog (question, permission, plan, menu) or other.
    Blocked { kind: BlockKind },
    Done,
    Error,
    /// The terminal is there; its program ended (`state != "live"`).
    Exited,
    /// Herdr doesn't know the address any more (or it is another terminal now).
    Gone,
    /// A remote machine that doesn't answer: not gone, unknown.
    Unreachable,
}
pub enum BlockKind { Question, Permission, Other }

impl SessionStatus {
    pub fn ready(&self) -> bool  { matches!(self, Idle | Done) }        // sendq::ready
    pub fn passing(&self) -> bool { matches!(self, Working | Blocked { .. }) } // sendq::passing
    pub fn stopped(&self) -> bool { matches!(self, Idle | Done | Error | Blocked { .. }) }
}
```

| From | To | Event (today) |
|---|---|---|
| (none) | Starting / any | `created` event or the first snapshot (`Radar::event`, `observe`) |
| Starting | Blocked{Other} | trust check sees "trust" on screen (`trust_check`) |
| any live | Idle/Working/Blocked/Done/Error | `status`/`turn` event: re-read with `hc::lookup` (`Radar::event`) |
| any | Exited | `state != live` in a lookup or snapshot (`observe`: a watch reports `exited`) |
| any | Gone | `finished`/`removed`/`lost` event (all three go to `Radar::gone`, which reports a watch as `exited`), missing from a resync (`drop_missing_local`), or `created_ms` differs (`observe`: "a new terminal now") |
| any remote | Unreachable | `hc::Lookup::Unreachable` |

The hook states fold into the same type: `idle`→Idle, `working`→Working,
`waiting`→Blocked{Permission}, `done`→Done, `ended`→Exited. The radar should
take whichever source is newer, so it gets one answer instead of two strings.

**What survives a restart.** `watches.json` (`book.rs`) keeps each watched
session's last status and every agent's last status (`seen`). `sessions.json`
keeps the hook view. On restart, `reconcile` compares these with Herdr's
snapshot and owes a report for anything that stopped or ended meanwhile. That
stays as it is; only the strings become `SessionStatus`.

**Stale cases.** A turn that ended unseen is caught by the turn count
(`turned`). An address reused for a new terminal is caught by `created_ms`. A
missed event is caught by the sequence gap, which triggers a resync. All of
this exists already; the enum only makes the comparisons
(`was == "working" && status != "working"`) typed.

**A resync reads rows.** `hc ls` gives one row per terminal, which says less
than an event: its status is a word (not `{app, state}`), and it has no
labels, no pids and no dates. So a row is only compared with what the radar
knows (`row_news`: status, turn, liveness); a terminal that moved, or that the
radar doesn't know, is read whole (`hc get`) and observed as after an event.
`Seen::of` builds a terminal's facts from either shape and keeps what a look
can't say (its app, space, account, name, when it was made) as it was known,
so a resync never blanks the agents in `state.json`.

---

## 2. Question sets (fix first)

Today a set holds `status` (`open`, `answering`, `answered`, `failed`,
`queued`) and `decision` (`None`, `auto`, `escalate`) as separate strings. It
lives only in memory (`Asks::inner.sets`), as do `noted`, `dismissed` and the
waiting text replies (`replies`).

### Proposed type

```rust
pub struct QuestionSet { /* id, session, created_ms (new), kind, tabs, ... */ pub state: SetState, /* … */ }

pub enum SetState {
    /// Read from the screen but not whole yet (a Claude dialog before its
    /// transcript has the other tabs). Not shown, not told to the brain.
    Reading,
    /// Shown to the brain; it hasn't said yet (40 s, then Escalated).
    Deciding,
    /// The tower answers it itself (the brain said `auto`).
    Auto,
    /// The user's to answer (`escalate`, by the brain, the rules or a timeout).
    Escalated { reason: String },
    /// Keys going in now (one at a time: `start_answering`).
    Answering { by: Answerer },          // User | Tower
    /// Submitted; the dialog hasn't gone yet (the radar closes it).
    Answered,
    /// A text question's reply, waiting for the session to stop working.
    Queued { reply: Reply },
    /// Typing stopped part-way; the user may try again.
    Failed { error: String },
    /// The user hid it while the dialog is still up.
    Dismissed,
    /// Over: the dialog went away. Why, for a late action on it:
    Closed { why: CloseWhy },
}
pub enum CloseWhy { AnsweredHere, AnsweredElsewhere, Replaced { by: String }, SessionGone, Unblocked, TimedOut }
```

On the wire, `status` stays a string and `decision` stays where it is:
Deciding/Auto/Escalated keep `"open"` with decision `None`/`auto`/`escalate`,
and Closed{..} sets are removed as today. So the panel and the Android app
don't change in step 1.

### Transitions

| From | To | Event | Today |
|---|---|---|---|
| (none) | Reading | the radar sees the session blocked with a new status line | `seen` → spawned thread |
| Reading | Deciding | the set is whole (`exact`), or ~8 s passed | the re-read loop in `seen` (today's fix), then `refresh` → `upsert` |
| Deciding | Escalated | the brain says `escalate`, the 90/10 rule or policy says so, or no word in time (a dialog 40 s; what is asked of the tower that gave the work, ten minutes) | `recommend` + `questions::decide`, the timer in `upsert` |
| Deciding | Auto | the brain says `auto` and the rules allow it | `recommend` |
| Auto | Answering{Tower} | auto-answer starts | `auto_answer` → `answer_as(auto)` |
| Auto / Answering{Tower} | Escalated | the screen now needs the user (`Held`), or typing failed | `escalate` |
| Escalated / Failed | Answering{User} | the panel, phone or CLI answers | `answer_as` → `start_answering` |
| Answering | Answered | submit went through (or a single-question dialog) | `set_status("answered")` |
| Answering | Escalated | answers filled without submit | `set_status("open")` |
| Answering | Failed | the driver stopped | `set_status("failed")` |
| Escalated (text) | Queued / Answered | reply typed now, or waiting for idle | `reply` |
| Queued | Closed{AnsweredHere} | the session goes idle/done and the reply goes in | `seen` → `due_reply` |
| Queued | Closed{SessionGone/TimedOut} | gone, too old (`REPLY_TTL_MS`), or the session moved on | `due_reply` → `Reply::stale` |
| any open | Dismissed | the user dismisses | `dismiss` |
| Queued, or closed as answered while its reply waits | Open | its answer is taken back | `take_back` |
| Answered, or closed as answered | Open, the user's | their answer isn't in the session's transcript, and nobody else answered it there | `landed.rs`: `look_for` → `not_there` |
| any but Answering | Closed{Replaced{by}} | the same dialog read again under a new id (same session, kind, tab titles) | `upsert` with `questions::redrawn` (today's fix). Today it replaces even an Answering set: the new rule waits for the typing to end |
| any | Closed{Unblocked / AnsweredElsewhere} | the radar sees the session not blocked; or an answer finds no dialog | `seen` → `close_where`; `answer_as` "already answered" (today's fix) |
| any | Closed{SessionGone} | the session ended | `Radar::gone` → `seen(.., "")` |

Refused transitions, each a value the caller turns into a message:
- **Answer an Answering set:** "already going in" (`start_answering`).
- **Answer a Closed set:** it is AnsweredElsewhere / Replaced / SessionGone,
  and the caller says that instead of "no question it can answer".
- **Answer a Reading set,** or a tab with no question: "not read yet" (today's fix).

### Restart

Today nothing is stored. The first `hc events` snapshot calls `observe` for
every terminal, and `seen` re-reads every blocked dialog, so the cards come
back (verified in the code path). What is lost:

- **The brain's decision and recommendations.** The rebuilt set is new
  (`noted` is empty), so the brain is told about it again, and an escalated
  question is announced to the user again.
- **`dismissed`:** a dialog the user hid comes back.
- **`replies`:** a text answer waiting for its session to stop is dropped
  without a word. The user was told "it goes in when it stops".

Proposal: keep `questions.json` with
`{id, session, created_ms, state, decision, reason, recommendations, replaces}` for open
sets, plus the waiting replies. At start, after the snapshot:
- If the session shows the same id on the same terminal, restore its
  decision, recommendations and dismissal.
- If it shows another id that is a redraw, it becomes Replaced, with what
  still fits carried over (as `upsert` does now).
- Otherwise it is Closed{Unblocked/SessionGone}: dropped quietly.
- A waiting reply whose session is still on the same terminal waits again;
  the first look at the session, which knows its turns, says whether it is
  still in time. Otherwise whose answer it was is told that it didn't go in.

---

## 3. Queued instructions (`tower queue`, `dispatch`)

Already persisted (`queue.json`, written before each answer and each
hand-over) and already recovered at start. The state is implicit across
fields, so the step here is to name it, not to change behavior.

```rust
pub enum ItemState {
    /// A session to start once `after` is done (`start` set, `session` empty).
    ToStart,
    /// Waits for other ids to be done first.
    WaitingFor(Vec<u64>),
    /// Waits for its session to be ready (idle/done, gap and take rules).
    Waiting,
    /// Claimed on disk before typing; the transcript, else `turn_before`, decides after a crash.
    Claimed { since_ms: u64, turn_before: Option<u64> },
    /// Won't go on its own; the brain was told once.
    Parked(ParkWhy),
}
pub enum ParkWhy { Gone, Replaced, AfterCancelled, StartFailed, NotTaken }

pub enum DeliveryState { Sent, Taken, Finished }   // Delivered{taken, finished}
// Removed from `items`: Delivered (moved to `delivered`) or Cancelled (id in `cancelled`).
```

| From | To | Event | Today |
|---|---|---|---|
| (new) | Waiting / WaitingFor / ToStart | `tower queue` / `dispatch` | `add_with`, `add_start` |
| (new) | Delivered | session ready and nothing ahead of it: sent at once | `add_with` → `work` |
| WaitingFor | Waiting | every `after` id finished | `after_done` |
| WaitingFor | Parked(AfterCancelled) | an `after` id was cancelled | `deliver`, `start_round` |
| ToStart | ToStart | too little room on the disk, without `--force` (`tower queue force`): it waits, its space's tower is told once | `start_round` |
| ToStart | Delivered / Parked(StartFailed) | started, or `tower start` failed | `start_round` |
| Waiting | Claimed | the session is ready and may take it (`may_send`) | `deliver` |
| Claimed | Delivered(Sent) | typed, and it is in the session's transcript (`arrived`); where no transcript can say: `hc send` succeeded and saw a turn start | `went_in` |
| Claimed | Waiting (tries+1) | `hc send` failed | `deliver` |
| Claimed | Waiting (`lost`+1) | typed, and it didn't reach the session | `lost` |
| Claimed | Delivered / Waiting | at start: is it in the transcript? (none to ask: did the turn count move?) | `recover` |
| Waiting (tried before) | Delivered(Sent) | before it is typed again: it is in the transcript after all | `deliver` |
| Waiting | Parked(NotTaken) | lost three times (a message goes back to its sender, a note is let go) | `lost` |
| Waiting / WaitingFor | Parked(Gone) | the session is exited or gone | `session_round` → `park` |
| Waiting / WaitingFor | Parked(Replaced) | same address, other `created_ms` | `session_round` |
| Parked | Waiting | `tower queue retarget <id> <session>` | `retarget_by` |
| Parked(Gone) | Waiting / WaitingFor | its session was reopened in another terminal (tried before: its transcript is asked first) | `follow` |
| Waiting / Parked | Cancelled | `tower queue cancel` (refused while Claimed; the user's answer to a card, while it goes in by itself, is only theirs to take back) | `cancel_by` |
| Sent → Taken → Finished | | turn count moved; then the session was ready again; or the session ended | `follow`, `session_round` |

**Stale and external cases are handled:**
- Unreachable machines keep waiting; the brain hears after 10 min.
- A session in `error` keeps its instructions, and the brain hears it once (`stuck`); a Claude Code or Codex session in `error` sits at its prompt and takes them at once (`Session::ready`).
- A message from another session to a Claude Code session working longer than `[queue] busy_deliver_minutes` is typed in while it works (claimed with the turn count that turn ends on, so a restart never types it twice), one at a time (`Book::busy_pick`).
- A retry within 10 min is the same item. The user's answer to a card is one only on that card, and only while the card hasn't asked again since.
- A session gone or replaced parks its items.

**Gaps:**
- A parked item never expires. It stays in `tower queue list` until someone
  cancels or retargets it. That is the "orphaned for gone sessions" case:
  correct (never dropped silently), but it piles up.
- `park` skips a Claimed item. That is right while it is being typed, but a
  claim left by a crash is only cleared at the next start.

Proposal: after N days parked (say 7), the brain is reminded once and the item
moves to an `expired` list kept beside `delivered`, without deleting it.

---

## 4. Jobs

Event-sourced: each change is a `job` line in `history.jsonl`, and
`history::jobs` folds them (the last `status` wins). So everything survives a
restart.

```rust
pub enum JobState { Working, Blocked, Done, Failed, Error, Exited }
impl JobState { fn open(&self) -> bool { matches!(self, Working | Blocked) } }
```

| From | To | Event | Today |
|---|---|---|---|
| (new) | Working | `tower watch` (`Watches::add`), `tower start`, `tower job start` | `job_start_on` |
| Working | Blocked | a watch fires on an unhandled block; the trust check | `fire_watch` → `job_watched`, `trust_check` |
| Working / Blocked | Done / Error / Exited | a watch fires on a stop or exit; startup `reconcile` | `job_watched`, `job_update` |
| any | Done / Failed | `tower job done` / `tower job failed` | `main.rs` |

**Gaps:**
- **Raw statuses are recorded.** A watch that fires on an idle session writes
  `idle`, but `reconcile` writes `done` for the same thing. With an enum,
  `SessionStatus` maps to `JobState` in one place: Idle/Done→Done, Exited/Gone→Exited.
- **Blocked never goes back.** A job that went Blocked (the watch fired and is
  consumed) is never moved back to Working or on to Done when the session
  carries on. It stays open until a restart's `reconcile` or the brain's
  `tower job done`.
- **Unwatched sessions never move their job.** A job started with no watch
  (`tower start --no-watch`, `tower job start`) changes only by hand.

Proposal: the radar already sees every status change. For a session with an
open job, it records the job transition itself (Blocked→Working,
Working/Blocked→Done/Error/Exited), and the watch only adds the report to the brain.

---

## Migration plan (safe steps)

Each step is its own commit, behavior-preserving except where noted, with the
wire strings unchanged.

0. **Commit the open question-card fixes first** (uncommitted on
   `tower-hooks-and-fixes`):
   - the `│` gutter and wrapped questions;
   - tab numbers counted from 0;
   - showing a dialog only once it's read whole;
   - `replaces` plus carrying a card over;
   - "already answered";
   - unread tabs.

   They are the behavior step 1 must keep. Their tests (`questions.rs`,
   `asks.rs`, `panel/questions.rs`) become step 1's regression suite. The
   voice-on-Mac setting is unrelated and can be committed separately.
1. **Question sets: the enum, in memory.** Add `SetState` and
   `fn next(&self, ev)`, and route every write in `asks.rs` through it:
   `upsert`, `escalate`, `start_answering`, `set_status`, `reply`,
   `close_where`, `dismiss`. Keep serializing `status`/`decision` exactly as
   today. Add a table test that walks every row above, including the refused
   transitions and the three external cases (answered in the terminal,
   replaced, gone).
2. **Question sets: persist** (`questions.json`, tied to `created_ms`), and
   restore at start as described above. This fixes re-telling the brain and
   re-announcing after a restart, dismissed cards coming back, and waiting
   text replies being dropped. Test: restart with a fake `detect`.
3. **`SessionStatus`** in `hc.rs`, with `status_word` returning it. Replace
   the string matches in `watch.rs`, `asks.rs` and `sendq.rs` (`ready`,
   `passing`, `stopped`). Fold the hook states into it. This is mechanical,
   and the compiler finds every use.
4. **Jobs:** add `JobState`, normalize what is recorded (`idle`→`done`), and
   let the radar move open jobs on status changes. The panel and Android
   chat filters (`done|failed|error|exited|blocked`) keep working.
5. **Queue:** add `fn state(&Item) -> ItemState` (read-only first), use it in
   `describe`, `waiting_for` and `sessions`, then add expiry for parked items.
   Storage is unchanged.

Step 1 is small (one file plus tests) and directly hardens the cards that
broke today. Steps 3–5 are independent of each other.

---

## As built

| Entity | Type and table | Stored as |
|---|---|---|
| Question set | `daemon/card.rs`: `SetState { phase, decision }`, `SetState::next(&Ev)`; `card::apply` is the only writer of `status`/`decision`/`error` | `questions.json` (new): the sets' wire words, plus `created_ms`, dismissed dialogs, waiting replies, `noted` |
| Queued instruction | `sendq.rs`: `Item::state() -> ItemState`, `Item::apply(ItemEv)`, `ParkWhy`, `Delivered::state/take/finish` | `queue.json` as before; new optional `parked_ms`, `expired` |
| Job | `history.rs`: `JobState`, `JobState::next(&JobEv)`, `follow`/`job_follow` | `history.jsonl` as before (job words) |
| Session status | `hc.rs`: `SessionStatus`, `status`, `status_live`, `block_kind` | its word everywhere (`watches.json`, `sessions.json`, `questions.json`, the state's agents) |
| Decision | `decisions.rs`: `Book` (`sync_questions`, `sync_merges`, `raise`, `failed`, `session_gone`, `space_over`, `answered`, `dismiss`), `State` | `decisions.json` (new): the open ones, the last 50 closed, `settled_prs` |
| Restart on an update (a conversation) | `restart.rs`: `Entry`, `Stage` (later, restarting, back, mending, done, refused, failed); `daemon/restart.rs` takes each step | `restarts.json` (new), by the conversation's id, written before each step |
| Mission (a space) | `missions.rs`: `State` (open, quiet, ready, closed), `step` (one look at every space: its sessions, requests and decisions in, `Effect`s out), `close` | `spaces.json`: `missions`, by space name |

Where it differs from the design above:

- **Question sets: phase and decision are two fields of one state**, not one
  flat enum. The decision has to outlive the phase it was made in (a card
  the user decides stays `escalate` while it is answered, fails, is tried
  again), and the wire keeps both. Deciding/Auto/Escalated are
  `Phase::Open` with `Decision::{Deciding, Auto, Escalated}`. The escalation
  reason stays in the set's `reason` field.
- **Reading** is held per session (`Inner::reading`: one reader per dialog
  screen), not as a set state: a set has no stable id until it is read whole.
- **Closed sets** are removed from the list as before, and remembered (last
  100, in memory) with why, so a late answer says how it ended. A late
  answer to a *replaced* card follows it to the screen and goes in when its
  tabs didn't change; a late answer to a *dismissed* dialog still up goes in.
  After a restart only the sets that closed at the restore are remembered.
- **Answered in the terminal** is `Closed{Unblocked}` (the radar saw the
  session go on) or `Closed{AnsweredElsewhere}` (an answer found the dialog
  gone), and it is acted on: the set's decision closes in the same step
  (`Book::answered_in_terminal`), the record gets its line once what was
  chosen is known, a screen read before it can't bring the card back, and
  the driver's keys stop once the set is closed (`Guarded`). A dialog still
  up that the tower can't read any more is `Closed{Unread}`: not answered
  (its decision `stopped`). docs/quiet-tower.md, "Answered in the
  session's own terminal".
- **Restart**: a restored set the brain never decided gets its 40 s wait
  again; one decided `auto` but not typed goes to the user (the tower doesn't
  type after a restart without a fresh look); a dialog being answered comes
  back `failed`: the user's own answer is on its card, to try again, and one the
  tower was answering goes to the user after five seconds. An answer in words is
  noted before it is typed (`asks/landed.rs`), and the session's transcript says
  whether its question is over or open again. Any dropped waiting
  reply (too old, moved on, gone, other terminal, not typed) is told, not only
  logged: the user's answer to the user, one the tower gave itself to the
  brain (`Asks::not_in`); and when its session still waits, the question is
  the user's card again. Only one of the tower's own that steps back because
  another answer to the same question goes in is just logged.
- **No word from Herdr** (`hc::Lookup::Unreachable`, `Shown::Unknown`: too
  slow, not running) is neither "gone" nor "answered": no set closes for it.
  The tower's own answer then goes to the user as a card; the user's own says
  that it didn't go in, and its card stays. A dialog that couldn't be looked at
  is looked at on the radar's next round (`Asks::look_due`), and one that can't
  be read as the tower answers it goes to the user.
- **SessionStatus::Blocked has no kind inside**: the kind is read with
  `hc::block_kind`, so a status compares equal exactly when the old strings
  did. Unknown words are kept (`Other(String)`) rather than mapped away, in
  `SessionStatus`, `JobState` and `ParkWhy`, so nothing on disk is lost.
- **Jobs**: the radar moves an open job only on changes it sees while up
  (not on its first look at a session), so the start's `reconcile` still
  reports what happened while the tower was down before the job moves.
- **Queue**: parked items expire after 7 days into `expired` (kept,
  retargetable; `cancel` says it expired). One parked by an older version
  counts from when this version first sees it.
- Report and alert words (`Pending.status` with `news`, alert levels) are a
  different vocabulary and stay strings.
- **Testing**: `HERDER_TOWER_TEST=1` makes a daemon handle only test sessions
  (`qfix-…`, `tower.test`), the ones the real tower leaves alone (README,
  "How it fits together").

---

## 5. Agendas and their tasks (`src/agenda.rs`, `src/daemon/agendas.rs`)

The ledger above the other machines: one **agenda** per request of the
user's (their words, the spaces it touches), one **task** per instruction
it went out as, tied to the send queue's ids (a retry, a re-prompt or a
follow-up adds an id to the same task). `dispatch`, `queue` (`add`,
`start`) and `start` (`track`) register in the daemon as the queue takes
the instruction; what goes out while the user's request is under half an
hour old joins its agenda, more for a session whose task waits on a
question is that task again, and work the brain starts on its own gets an
agenda with `origin: tower`. What the user types in a session's own
terminal (its prompt hook, and nothing the tower typed: `daemon::typed`)
is an agenda with `origin: terminal` (`Ledger::typed`): one task, running
from the start, with no queue id; more typed there while it is unfinished
is a follow-up of it, and nothing the tower hands that session joins it.

```rust
pub enum TaskState { Queued, Running, Blocked, DoneClaimed, Verified, Failed, Stalled, Abandoned }
pub enum TaskEv { Delivered{..}, Working, Blocked{question}, Claimed{said}, Verify{how}, Fail{why}, Stall{why}, Requeue{queue_id, text}, Abandon{why} }
pub enum AgendaState { Open, Done, Closed, Abandoned }
```

| From | Event | To |
|---|---|---|
| queued, stalled | delivered (the queue's id went in; a new session's first task) | running |
| queued, running, blocked, stalled | the session works (Herdr, hooks) | running |
| any open | the session is blocked (dialog), or its turn ends asking the user | blocked |
| any open | its turn ends with a message (Stop hook); another instruction went in after it | done-claimed |
| done-claimed, handed out by the tower | the message, read by a model, says all of it is finished (`reading::Says::Finished`) | verified |
| done-claimed, handed out, `[agenda] read_claims = false` | the message says it's done and names what it was asked | verified |
| any open | `tower job done`, `tower agenda verify` | verified |
| any but verified, abandoned | it says it couldn't, StopFailure (but at the account's usage limit: see below), `tower job failed`, `tower agenda fail` | failed |
| any open | its turn ends at its account's usage limit (StopFailure, read as `limited`) | as it was: not judged while its session moves to another account or waits for one (`daemon::failover::holds`); its next turn there decides |
| any open | parked / expired in the queue, the session exited, vanished or is another terminal, error, never took it after a re-send, no progress 25 min, an id the queue has no trace of | stalled |
| any | `tower agenda requeue`, the reconciler's re-send, a follow-up, a parked id retargeted | queued |
| failed, never retried (`retries` 0), at `tower tell decisions|results`, unless `[agenda] retry_failed = false` | the daemon sends it once more by itself | queued (`retries` 1) |
| failed after a retry | it becomes a `failed` decision for the user (`raised`), once | failed |
| any but verified | the queue id cancelled, `tower agenda abandon`, `close --force` | abandoned |
| done-claimed, typed by the user in a terminal | (they saw its turn end there) | verified |
| any, of origin `terminal` | more typed in its terminal while it is unfinished | running |

What the user typed (`typed_there`: a task without a queue id, in an agenda
of origin `terminal`) is never news for a brain (`Ledger::news` skips it),
is never sent again or made a decision when it fails (`failures`), and
doesn't count as work asked of its session (`at_work_on`, the idle check).
What a tower hands out for such a request is listed in the same agenda and
is a task like any other: checked, sent again, told. Once all of it is
settled, the tower of its space hears so (`owes_last_word`): two minutes
after the last task, and not while the user talks with that tower or is at
the window they typed it in (`news_while`). What is handed out after that is
told once it is done too, only what is new, and never without new work in
between (`last_word_ms`). A typed turn that broke off (its window was closed,
or it said it couldn't) holds none of this up. What was only typed, and so
seen, owes nothing. A request has one receipt, and one more when more was
handed out for it since and is done (`Ledger::receipt`).

The words a turn ends with count only for a task that went in before that
turn began. The user's answer on a card waits while its session works; it
becomes their request there as it is typed in, not as they tap.

**Reading the claim** (`src/reading.rs`; `[agenda] read_claims`, on by
default). What a session says at the end of a turn is read beside the task
it was handed, by the model the tower reads other messages with
(`Ledger::next_to_read`, `was_read`), on a thread of its own: the
reconciler and the sessions never wait for it, and the ledger isn't locked
meanwhile. The answer is one of five:

| It says | The task |
|---|---|
| finished | verified |
| part: some of it is still to come | done-claimed, and each later message of the session is read for it too, also after another instruction went in (what that turn asks or couldn't do is not this task's). The space's tower gets one note only when nothing has followed for 30 minutes with the session at rest (`GRACE_PART_MS`) |
| failed: it couldn't be done, or not all of it, or was given up | done-claimed; one note after 3 minutes, with `tower agenda fail` in it: only the tower's look makes it a failed task. Later messages are read as well |
| other: about different work | done-claimed; one note after 3 minutes; later messages are read as well |
| unsure, or no answer in two tries | done-claimed; one note after 3 minutes |

An answer about a message that isn't the session's last any more, or about a
task settled or sent again meanwhile, says nothing. A session that ends with
a part still to come leaves the task stalled, and that is one more note. A
task that is in trouble only by what was read (`Task::towers_own`) is the
space's tower's to settle: its note never shares a line with anything else
and ends with `TOWERS_ONLY`, nothing is said aloud, it is never in a
reminder, never sent again by itself and never a decision. (Stalled for any
other reason, an error or no progress, it is told as ever.) What the user
typed themselves isn't read.

Refused moves are values (`Refused::Same`, `Settled`, `NotNow`): once a
task is failed, verified or abandoned, what its session does next is the
next task's. An agenda is `done` by itself once every task is verified or
abandoned (and open again if one is requeued); `closed` and `abandoned`
are said by hand, and `close` refuses while tasks are unfinished unless
`--force`.

**The reconciler** runs every 20 s and at once on any hook event or
registration. Facts are gathered outside the ledger's lock (the queue's
`fact(id)`, one `hc` lookup per session, the hooks registry, the open
question cards, and, for a task working a while with no other sign of
life, a look at its screen with the digits left out); `Ledger::step`
applies `assess` to each open task; `Ledger::news` says what the brain
should hear: a task in trouble once per state and reason, after a grace
(45 s; 3 min for an unverified claim, since the brain usually judges it
from the watch report; 30 min for a question the user hasn't answered),
an agenda of two tasks or more when it is all done, and up to three
reminders, six hours apart, of what was told and is still unfinished.
Notes go through the radar's outbox as kind `agenda` (`News::Asked`: from
a space out of focus they come through, marked).

**Restart**: the ledger is written whole after every change (a synced
temporary file, then a rename); an unreadable file is kept aside. At start
the reconciler waits for the radar's and the queue's own reconcile, then
looks at every open task again: what ended or finished while the voice was
down moves then.

## 6. Missions: a space with an end (`src/missions.rs`, `src/daemon/missions.rs`)

One state per space, moved by `missions::step` every 20 seconds (and at
once when a session starts, stops or ends), from what the daemon sees: the
space's live agent sessions, its requests (agendas) and its open
decisions. Kept in `spaces.json` (`missions`). docs/quiet-tower.md, step 5
and 8, has the commands and the JSON.

| From | Event | To |
|---|---|---|
| (none) | a session is seen in the space, a goal is set, `tower launch` | open |
| open, ready | no live session (and it was seen with one, or is older than 10 min) | quiet: held news read, its decisions close but its merges |
| quiet | a live session there | open |
| quiet | 24 h without one | quiet, archived: out of the listings, its merges close |
| open | a goal, not standing, a finished request, none unfinished, no open decision | ready: the brain is asked for a closing report (once) |
| ready | a new request, a new decision, `standing on`, the goal cleared | open (its report dropped) |
| ready | every session idle or done for `[spaces] auto_close_hours`; or quiet for a day after being ready | closed (as below, without `--force`) |
| any | `tower space close` (refused while a session works or is blocked, unless `--force`) | closed, archived: sessions ended, clean worktrees removed, the report in the record |
| closed | `tower space goal` with a goal, a session opened there by the tower | open (it starts over) |

- Closed stays closed whatever is seen there.
- A standing space never becomes ready and is never closed by the tower.
- When Herdr can't be asked about its sessions, nothing moves that round.
