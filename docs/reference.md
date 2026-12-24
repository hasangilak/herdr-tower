# herdr-tower: the full reference

A voice control tower for [Herdr](https://herdr.dev). Talk to it, and it
steers every Claude Code and Codex session you run in Herdr, on this Mac and
on every machine added with `hc machine add`. It answers out loud.

Screenshots of the panel are in the [README](../README.md). This page is the full reference:
how each part works, in detail.

The design and every state of both windows is drawn in
[docs/quiet-tower.html](quiet-tower.html); the contract is
[docs/quiet-tower.md](quiet-tower.md).

Everything that listens and speaks runs locally, in one Rust binary:

| Part | What | How |
|---|---|---|
| Ears | Whisper large-v3-turbo (q5) | [whisper-rs](https://crates.io/crates/whisper-rs) → whisper.cpp on Metal, in process |
| Mouth | Kokoro-82M | [loqui](https://crates.io/crates/loqui) → ONNX Runtime with a pure-Rust G2P (no espeak, no Python) |
| Microphone, speakers | | cpal, rodio |
| Radar | every terminal's status | `hc events` here, `hc exec --on <machine> hc ls` there |
| Brain | a Claude Code (or Codex) session named `tower` | drives the others with `hc` |
| Talk key | Control, anywhere on the Mac | a listen-only CGEventTap in the daemon |
| Window | `tower orb` ([GPUI](https://gpui.rs), Zed's UI framework) | one floating orb (how it moves says what the tower is doing, its number how many decisions wait), its panel and the full window |

Measured on an M5 Pro: Kokoro makes speech about 8× faster than real time
(first sentence in ~0.2 s); Whisper turbo transcribes a 4-second request in
~0.5 s.

## Use

```sh
tower up            # the orb, the voice (Herdr terminal tower-voice) and the brain (terminal tower)
tower up --show     # ... and show the brain in a Herdr tab
tower up --no-orb   # ... without the orb
tower down          # stop the voice and the brains (the orb stays, faded: click it to start again)
tower model [<model>] [--effort <level>] [--restart]   # what the tower's brains run on (default: claude-opus-5-5 at high effort); a change applies when a brain restarts
tower session-model [<model>|default] [--effort <level>|default]   # what the sessions the tower opens start on (default: claude-opus-5-6 at xhigh effort)
tower mute on|off|toggle|status   # the tower says nothing, on the Mac or a phone; cards and replies still appear (kept across restarts)
tower mac-voice on|off|toggle|status   # play everything it says on this Mac, never on a phone (full window: Settings > Voice; kept in config.toml)
tower tell [decisions|results|everything]   # how much it tells you: what you must decide (the default), also a receipt per finished request, or every note as before
tower tell --voice off|decisions|replies    # what it says out loud: nothing, a decision once and nothing else, or its answers too (the default)
tower undo [<id>] [--force]         # take back what the tower just opened for you (a session, a launched space); tower acts lists what it opened and what it assumed
tower decisions [--space <space>]   # what only you can decide, most pressing first; tower answer <id> --choice <n> | --other "…", tower dismiss <id>
tower take-back <id> --why "…"       # a tower takes back its own raise that is moot; the record says who, when and why
tower hold <id> [--reason "…"]      # on hold: listed under On hold, not counted or said, back when it changes or what it waits for is done
tower unhold <id> [--why "…"]       # back to waiting for you: counted again, said once
                                   # (a merge that was on hold is never merged by the tower itself, only by your press)
tower orb           # just the orb
```

Then:

- **Tap Control** (alone, anywhere on the Mac): speak; a pause ends the take,
  another tap sends it at once. **Hold Control**: talk while holding, let go
  to send. Control with another key (ctrl-c, ctrl-r, ...) is left alone.
  Talking over the tower hushes it.
- **The orb** floats over every window, on every Space: a small cup of
  liquid that turns, wobbles and boils. Its mood follows the tower: calm and
  pale blue when ready, icy cyan with a breathing halo while it listens to
  you, periwinkle with a halo that throbs on each beat while it replies, lively and
  spinning while it understands, its opening turned up while it thinks, a
  quicker beat while it speaks, faded when off, breathing in standby. An
  amber number on it says how many decisions wait for you (those of muted
  spaces left out; no number when there are none; `9+` past nine). It
  reaches for the pointer, gives where you press it and sloshes when
  dragged. Hover to peek at the panel (below): it goes when the pointer
  leaves the orb and the panel; a click inside it keeps it, with the
  keyboard. A click on the orb opens the panel when it isn't showing and
  closes it when it is (a peek or kept), and it doesn't peek again until the
  pointer has left the orb; Esc closes it too. Right-click shows the tower's own terminal,
  ⌥-click mutes or unmutes the tower; drag it anywhere (it comes back there
  next time). ⌘⇧K, from any app, shows or hides it. It is its own small
  window (no Dock icon), so it works with Herdr closed.
  `HERDER_TOWER_ORB_PEEK=off` keeps hovering to one line (what it last heard
  or said).
- ⌘⇧Space also talks and ⌘⇧Esc hushes, from any app (the orb handles them).
- `tower mode handsfree`: always listening; start with "Tower, ..."; say
  "stop" or "hush" to cut it off. `tower mode ptt` is the default.

The orb is the liquid orb from the orbs prototype (`eyz/orbs`, `index.html`
with its default settings) rewritten in Rust: its liquid-drop physics in
`src/orb/liquid.rs` and `src/orb/sim.rs`, its raymarched shell as a Metal
shader in `src/orb/orb.metal` (GPUI draws everything else on top). A light
screen gets the prototype's light look (navy on beige), a dark one its glow
look (blue on black); either backdrop becomes transparency.
`HERDER_TOWER_ORB_LOOK=light` or `glow` picks one. How each phase moves it
is `Drive` in `src/orb/render.rs`.

The orb used to be a Herdr mod showing the `orb-*.png` artwork; its source
is still in `mod/tower`, but `tower install` no longer puts it in Herdr, and
takes the keys it added (⌘⇧K, ⌘⇧Space, ⌘⇧Esc) out of Herdr's `keys.json`:
the orb has them now.

### The quiet tower

The tower does the work and keeps the record. It puts something in front of
you in two cases: you asked, or the decision is yours. Everything else it
writes down. The whole design is in
[docs/quiet-tower.md](quiet-tower.md).

**How much it tells you** is one setting, `tower tell` (or Settings in the
full window; `[tell] level` in config.toml):

- `decisions` (the default): only what is yours to decide, and answers to
  what you ask. Finishes, deliveries, routine answers and the brain's own
  notes go to the record, unspoken.
- `results`: also one receipt when a request you made is finished.
- `everything`: every delivery, finish and note is told and spoken, as the
  tower did before. (The windows below still show the queue and the reply
  to what you asked; all of it is in the Record.)

**What it says out loud** is a second setting, `tower tell --voice` (or
Settings > Voice; `[tell] voice` in config.toml): `off` (nothing: the same
as `tower mute on`), `decisions` (a decision, once, in one sentence, and
nothing else) or `replies` (the default: it also answers out loud when you
ask it something). `tower mute off` goes back to whichever of the two it
was.

**A command gets a receipt, never a question.** Ask for a session or a
space and the tower takes the defaults, opens it, and keeps what it opened
and what it assumed (the account, the model, the folder or worktree, the
space, the name): the reply shows that as a line with chips and an
**Undo** button. `tower undo` ends what was opened (and removes the
worktrees made for it, when nothing in them would be lost); it refuses,
saying why, when a session was given more work since or its worktree holds
changes, unless `--force`.

**Names you can read.** A session is its space and what it works on:
`sandbox › mediaroom` where it is written, "the mediaroom session in
sandbox" where it is said (its own name when it has one, else its project).

Per space, `tower space follow <space>` lets that space's receipts reach
you as they land, and `tower space mute <space>` keeps its decisions in its
own view, off the orb's number and out of the main queue (`unfollow`,
`unmute` undo them).

**A decision** is the one thing shown to you as a card: a question a session
asks that the tower leaves to you, a turn that ended waiting for you, the
pull requests of one repo waiting for your merge in one space, something
the brain raised (`tower raise`), or a task that failed again after the
tower sent it once more. Each session's question and each raise is a decision
of its own; your answer goes to who is on its card. They form **the queue**,
ordered by sessions waiting × how long they have waited, heaviest first.
`tower decisions` lists it; `tower answer <id> --choice <n>` or `--other
"<your words>"` answers one, `tower dismiss <id>` takes one off. A decision
you want to wait on ("wait for the ingest filters, then we go for prod") is
put **on hold** instead: its card's Hold, `tower hold <id> --reason "…"`,
the phone, or just telling the tower. It stays listed under On hold with
your words but leaves the count and is never said, until it is updated (new
commits or checks on its PR, its session raises or posts about it), a PR
your words name merges (or one that reads as what you waited for), or you
let it go (`tower unhold <id>`). A tower or a session does these for you only
on what you said to it since the card came up (`--user-said "<your words>"`
when something else came in between); else the card stays yours.

### The floating panel

Hover the orb, or click it: a glass panel, 380 × 640 (built with
[GPUI Kit](https://gpui-kit.com) on macOS's own blur). It shows what needs
you and nothing else:

- **The status line**: how many decisions are yours, in amber, and how many
  spaces have a session at work; under it, faintly, what the tower last
  heard or said. **Mute** is the tower-wide mute; **Full window** opens the
  window below in this panel's place: the panel closes.
- **The queue**: one card open, tagged **Next**, the rest as rows under "N
  more waiting"; a click on a row opens it instead (**Picked**). A card says
  its space, why it is yours, how many sessions wait and for how long, and
  what is asked.
- **The spaces**: each open space as a chip: an amber count of what needs
  you there (an outline when the space is muted), a pulse while it works, a
  tick at rest; "+ N quiet" for the rest. A chip opens that space in the
  full window.
- **The reply** to what you last asked the tower, above the input, for ten
  minutes (✕ closes it, a click leads to the record); while the tower works
  on it, one line of what it is doing. When the tower opened something for
  it, the reply is its receipt: what was opened, what was assumed as chips
  (why, on hover), and **Undo**; undone, it says "Closed it. Nothing else
  changed."
- **Make it a rule**: after you answer a card, its receipt line stays about
  eight seconds with "Make it a rule". One tap asks the tower of that space
  to answer that question that way from now on (a behavior you can read,
  change or undo). It is never offered for a merge, a permission, a failed
  task, or anything about a deploy, a delete, production data, secrets or
  money.
- **The input**: type in the pill at the bottom: Enter sends, Shift+Enter
  starts a new line, Esc closes the panel. While you talk (Control or
  ⌘⇧Space), what you say appears in it as you say it, transcribed every
  second or so, then the final text, which goes to the brain as any spoken
  request. If the input already holds a draft (text you typed, an image or
  file you attached), what you say is added after it instead, and nothing
  goes until you press Enter, which sends the text and the attachments
  together.

**Cards.** A question a session asks goes one question at a time, as the
terminal dialog does: the tower's three recommendations as answers (the
first its pick, with why; placeholders while they come), the session's own
options one tap away, and **Other** for your own answer: type it, hold
Control and say it, or add files. A tap on an answer of a single question
sends it; several questions end with a review, then Submit. The tower
types the answers into the session, the card says how that goes, and when
several sessions asked the same thing they all get the answer. If typing
stops half way, the card says so and offers the session or another try. A
merge card lists its pull requests, into dev before into main, each with
its checks and where its review stands ("Review: 2 critical, round 2",
in amber until it is agreed); its button asks about one (a review that
isn't agreed is said among what to mind, and the merge is still yours), "Confirm" merges it (a PR whose
checks fail takes a third step, from its own row; a draft or a conflict is
held back). A check that never really ran says so, with the reason; one that
did fail can be repaired by the PR's session at a press (`tower pr resolve`),
or, while that session is there, by itself with `[prs] repair_failed_checks = true`. "Merge all 3" is confirmed once for the whole chain, and the
tower merges the PRs in order by itself, each as the card showed it (one with
a new commit since, or that goes into another branch by now, stays on the
card and says so): it waits for GitHub between
them, has a PR that fell behind or conflicts fixed by its session, and
only hands one back to you (once, saying why) when it can't be fixed. What the brain raised shows its choices as buttons, the
tower's pick in amber with its reason, and Other; a task that failed twice
offers "Try again" and "Drop it". An answered card leaves a one-line
receipt for about two seconds. ✕ dismisses a card.

**Number keys** answer the open card: 1 is its first answer, 2 the next, and
on a merge or a review they press its buttons. They count while the message
is empty and no other field has the keyboard (a Persian or Arabic
keyboard's digits too).

### The full window

"Full window" opens the tower's window in the floating panel's place (the
panel closes), about 960 × 640 at first, the same glass. Move it by its top
(the header strip, or "Tower" at the top of its sidebar) and resize it by
its edges, down to 820 × 520; it opens where you left it, at that size.
The orb remembers which of the two you use. Once you open the full window
you are in full mode: a click on the orb minimizes the full window into the
orb, kept as it is (the same page, what you typed), and the next click
brings it back; hovering the orb doesn't bring up the floating panel. Esc
and the round minimize button beside "Floating" minimize it too.
**Floating**, beside
"Tower", switches back: the full window closes, the floating panel opens,
and the orb opens the floating panel from then on. The mode is kept in
`window.json` with the window's spot and size, and so is the view the
window shows (`view`, e.g. `space=M5 Pro`): a restarted orb opens the
window there again. A space view stays while the tower doesn't list the
open spaces yet (a tower that has just started lists none for its first
seconds), and falls back to All only for a space that is really gone:
the tower doesn't list it, and Herdr doesn't have it either. Both windows show one model:
a card answered or picked in one is so in the other. A sidebar on the left: **All spaces** with the count of what is
yours, each open space with its mark and a line (its sessions, "standing",
"ready to close"), **New space**, the quiet spaces and what closed today
folded into one line, and **Record**, **Shots**, **Projects** and
**Settings** at the foot. The pane beside it shows:

- **All spaces**: the queue, beside the open spaces as missions: each
  one's goal (or what it is asked now), how far its request is ("3 of 5",
  "ready to close"), its sessions, whether they have their own worktrees,
  and how many messages they wrote each other.
- **A space**: its goal and what counts as done (the **Goal** button
  changes them, or makes it a standing space), **Follow**, **Mute** and
  **Review PRs** (with a line per open PR on where its review stands), its
  closing report with **Close this space** once it is ready (and when it
  would close by itself), what needs you there (a muted space's decisions
  show only here), its requests, its sessions (status, last words, worktree
  and branch, dev port), and the latest of the thread between its sessions:
  who wrote to whom and when, each message's first lines, and the whole of
  it (with Copy) on a click.
  Its head says when it has a tower of its own; what you type under it
  goes to that tower, and its reply shows there (with none running: to the
  main tower, with the space named).
- **A session** (a click on its row): what it was asked, what it last
  said, its screen as it is now (read again every couple of seconds), the
  card that waits on it, and **Show in Herdr**. Show in Herdr (here, on a
  blocked card, and on a planner that waits) does three things:
  - Herdr goes to the session's space and tab.
  - Herdr comes in front of the app you're in.
  - The tower's window steps out of its way: the full window goes into the
    orb, and the floating panel closes. A click on the orb brings either one
    back.

  If the session can't be shown, the reason appears under the button.
- **New space**: a goal, or a whole ticket pasted as it is, said in its
  conversation, and a **Project** (none picked: the tower's brain picks). A goal whose first
  line names the repos ("open sessions in eyzflow and mediaroom: …") shows
  what the tower will do (the name it gives the space, the sessions it
  opens and on which account, their worktrees), and **Launch** is the
  confirm. Any other goal gets **Draft the space**: the tower's brain reads
  the ticket ("Reading the ticket…", a few seconds) and shows the draft as
  a card: the space's name, its goal (the ticket's title), done when (its
  acceptance criteria), each session's repo and why it is in it, and the
  project and account, with a **Review its PRs** switch under it (on: each
  PR its sessions open gets a reviewer; it is under the plan of a goal
  whose first line names its repos too). **Launch** opens exactly that; **Adjust it in
  words…** with **Redraft** gets a new draft in its place ("leave the
  dashboard out", "call it msg-translation"); **Start over** drops it.
  Nothing opens before Launch. The whole ticket goes to the sessions as
  their brief; the space's header keeps the title. Several new spaces can
  be in draft at once: **+ New draft** starts another and the first waits
  in **Spaces in draft** above, as you left it, until you launch it or
  delete it (its ×); a click opens one again. They are kept in
  `~/.local/share/herder-tower/new-spaces.json`, so closing the window or
  restarting the tower loses none.
  **Plan as a page** or **Plan as a whiteboard**, under the draft, shows
  you the plan before anything opens: the tower's planner (a Claude Code
  terminal of the tower's, `tower-planner-p7`, on your default account and the
  brains' model) reads the ticket, the draft and the repos, writes the full
  plan (each session's part and its order, how the repos fit together, the
  risks, the open questions, how it is tested) and publishes it to your
  claude.ai account, private, as an HTML page or a Whiteboard ("The tower's
  brain is writing the plan… (it reads the repos first: about five minutes)", then **Plan · page ·
  Open**). Under the card is the chat about it: ask about the plan or
  change it ("which session starts first?", "leave the dashboard out") in
  "Ask about the plan or change it…" with **Send**; the planner's answers
  come in under yours, a change it makes to the draft shows on the card,
  and a change to the plan republishes the same artifact. A planner that
  waits on a question in its terminal (a permission to publish) says so,
  with **Show in Herdr**; one that fails says why, with Plan again.
  **Launch** then hands each session the plan's link and its own part of
  the plan; **Start over** ends the plan. The planner never launches,
  opens a session or edits a repo.
- **Record**: the history, newest first, each row with its time, what it is
  (You asked, Tower replied, Started, Finished, Needs you, Between
  sessions, Answered for you, Note, Receipt, Decision raised, Decision
  answered, Ready to close, Space closed, …), where and who, and its words;
  chips narrow it to one space, and opened from inside a space it starts
  there.
- **Shots**: the gallery of what sessions sent (see Screenshots below).
- **Projects**: what the tower knows of your work, a card each: its name,
  account, what it is, and its repos with what each is for. **+ Add
  project** and **Edit** open one form (name, an account pick, about, and
  the repos one per line, `<folder> — <its role>`); **Remove** asks once.
  It saves through `tower setup add|remove`. The roles are what a draft
  reads to pick the repos a ticket needs.
- **Settings**: how much it tells you; the tower's model (the model and
  effort its brains are started on, what the running one uses, and
  **Restart the tower's brain** when a restart is needed for a change to
  apply); the voice (Off, Decisions, or Replies and decisions; and, as a
  switch of its own, always on this Mac); how many questions it answers for you; Follow and Mute per open
  space; the behaviors; pairing a phone; the Claude accounts; the
  projects, with the way to their page.

Screenshots carry a small badge naming the Claude account of the session
that sent them: the default account (the first `tower accounts` lists)
outlined, any other filled with a colour picked from its name. A space's
line says the account when all its sessions share one.

Attachments work as in Claude Code and Codex: paste a screenshot or a file
copied in Finder, drop files on the window, or pick them with +. Each becomes a
token where you were typing, `[Image #1]`, `[Video #2]`, `[File #3: name]`;
delete the token and the file goes with it. The message reaches the brain like
a spoken request, with the files' paths in token order (copied to
`~/.local/share/herder-tower/attachments` first, so they stay put).

What the tower hands out and what comes of it lives in
`~/.local/share/herder-tower/history.jsonl` (append-only), the file the
Record shows: `tower watch` starts a job, the watch report ends it, the
brain adds the outcome (`tower job done`) and session summaries (`tower
summary`). An entry with `"record": true` was written down, not told.

Things to say: "What's everyone doing?", "Tell the eyzflow session to run
the tests and fix what fails", "What is Codex on the VPS asking?", "Approve
it", "Start a Claude session in sooner-app-web and have it look at the login
bug" (add "on the <name> account" for another account), "Open a space for
the login redirect". The brain hands off work (`tower start` for new
sessions, `tower launch` for a space), calls `tower watch`, and answers
what you asked. What a session then needs from you comes as a decision;
its finish is in the record (or a receipt, at `tower tell results`).

### Spaces are missions

A space with a goal is a mission: it has a goal, what counts as done, and
an end. `tower space goal <space> "<goal>" [--done-when "<…>"]` sets them
(or the Goal button in the space's view). With no goal after the space it
only shows the goal and its history (`--done-when` alone sets only that);
`tower space goal <space> ""` clears it.

The goal follows your requests: when you ask for something in a space
that adds to what it is for (of its tower, of the main tower about it, or
work the tower hands out there for you), the tower rewrites the goal and
its done-when, keeping what the space was first for, and keeps every
version; a request that is a step toward the goal leaves it. The Goal card
says "updated by your request at 3:55 PM", the request, and the earlier
versions, folded. Your own edit wins. `tower space goal-request <space>
"<words>" [--dry-run]` weighs words as such a request by hand.

- **open**: it has sessions at work.
- **quiet**: its last session is gone. What was raised there closes (a PR
  waiting for your merge stays yours). A day later it is archived: out of
  the listings, back when a session opens there again.
- **ready**: every request there is finished and nothing waits for you.
  The brain writes its closing report (`tower space report`), which the
  space's view shows with "Close this space".
- **closed**: `tower space close <space>` (your word, or the button) ends
  its sessions, removes the worktrees the tower made for it, each only when
  clean (one with uncommitted or unpushed work is kept and named; branches
  always stay), and puts its report in the record. It refuses while a
  session there works or waits for you, unless `--force` ("Close anyway").
  A ready space whose sessions have all been idle for `[spaces]
  auto_close_hours` (off by default; say 24 for a day) is closed the same way by itself.

A space with no goal is yours as it always was: never ready, never closed
by the tower, no worktrees. So is a **standing** space (`tower space
standing <space> on`), goal or not.

**One sentence opens a space.** `tower launch "Fix the login redirect"`
names the space from the goal (its first two words that carry meaning:
`fix-login`, with `-2` if that is taken), takes the repos (those its first
line names, else a project's), makes the Herdr space, opens a session per
repo on its account, sets the goal and hands the whole text out as the
first request. The space's goal is the ticket's title (the line after the
one that asks for sessions, else the first line) and what counts as done
is its "Acceptance criteria", "Definition of done" or "Done when" section,
if it has one. It asks nothing and prints what it assumed; `--dry-run`
prints the same plan and does nothing.

**A ticket drafts its own space.** `tower launch "<ticket>" --draft`
has the tower's brain read the ticket (one headless `claude -p` on your
default account, `[brains] model` at low effort, no tools, about 6 s)
beside your projects and every folder under the roots with a line on
each, and print the draft: the repos it needs and why, the space's name,
its goal, done-when, the project and account. Nothing is opened; a folder
the tower doesn't know is left out and said so. `--adjust "<what to
change>" --prior '<the draft's JSON>'` redrafts it. The draft is launched
as it is with `tower launch "<ticket>" --repo <folder> [--repo …] --name
<space> --title "<goal>" --done-when "<…>" [--account <a>] [--setup
<project>]`, which is what New space's Launch runs. In the full window,
New space has a conversation beside the form, as a space has: say the
ticket there, then what to change, and the brain drafts and redrafts it
there; Launch hands that conversation over (`--story-file <file>`), and
the new space's own conversation opens with how it was created.

**A draft is planned before it opens.** `tower plan new --form
page|whiteboard --draft '<the draft's JSON>' --ticket-file <file>` (New
space's **Plan as a page** / **Plan as a whiteboard**) starts the tower's
planner: one Claude Code terminal the tower owns (`tower-planner-p7`, shown in
a tab called `planner: <space>`: in that space when Herdr has it, else in
a space of its own of that name, which goes when the planner ends, never
in the space the window shows; on the default account and the `[brains]` model and effort, in
`~/.local/state/herder-tower/plans/<id>/` with `ticket.md`, `draft.json`,
`instructions.md` and the `plan.md` it writes). It writes the full plan,
publishes it as an Artifact on your claude.ai account (an HTML page, or a
Whiteboard from the account's Whiteboard type: a block per session, arrows
for what waits for what, a section for the risks and questions), and says
so (`tower plan published <id> --url <link>`). Then it waits: what you say
(`tower plan say <id> "…"`) reaches it through the send queue, its answers
come back the same way, and a change you agree to is a revised draft
(`tower plan draft <id> --json-file <f>`) and the same artifact
republished. One plan at a time: a new one, Start over or a launch ends
its planner. `tower launch … --plan <id>` gives each session the plan's
link and its own part of `plan.md` (6,000 characters at most), and closes
the plan. The planner may read anywhere, write only in its folder, and
run `tower plan`; it may never launch, start or queue anything, or edit a
repo.

A **project** (a setup, kept as `[[setups]]` in config.toml; the first is
the default) is a name, a Claude account, a line on what it is, and the
repos that get a session each with a line on what each is in it:

```sh
tower setup add "EYZFlow" --account default --about "the video platform agencies run on" \
  --repo "~/Work/eyz/eyzflow=the web app and its API" \
  --repo "eyz-mediaroom-serverless=the media backend"    # a folder's name is enough
tower setup add "EYZ" --was "EYZFlow" …                  # renamed in its place
tower setup remove "EYZFlow"
tower setups [--json]                                    # {"setups":[{"name","account","about","repos","roles":{repo: role}}]}
```

```toml
[[setups]]
name = "EYZFlow"
account = "default"
about = "the video platform agencies run on"
repos = ["~/Work/eyz/eyzflow", "~/Work/eyz/eyz-mediaroom-serverless"]
roles = { "~/Work/eyz/eyzflow" = "the web app and its API", "~/Work/eyz/eyz-mediaroom-serverless" = "the media backend" }
```

A table from before, with no `about` or `roles`, reads as it always did.

**Worktrees.** A session the tower opens for a mission (`tower launch`,
`tower start --space <space>`) works in a git worktree of its repo,
`<repo>/../.tower-worktrees/<space>/<repo>` on a branch `<space>/<repo>`
(a space's name over 64 characters gives a short part instead, the words
of its last part and a hash of the whole: `bug-cache-warmup-3fa29c/<repo>`,
so a branch stays far under GitHub's 255 bytes; a worktree or branch made
before that is kept as it is),
with the repo's untracked `.env*` files copied over and a dev port of its
own from `[spaces] port_range` ("3000-3050"). Both are said in its first
instruction, kept on its terminal's labels and shown in its space's view.
Not in a space with no goal, a standing space, a folder that is no git
checkout, on another machine, or with `tower start --no-worktree`;
`[spaces] worktrees = false` turns it off everywhere. Such a space opens
on a **home tab** (a shell in `.tower-worktrees/<space>/`), with its
sessions in the tabs after it. Herdr's sidebar nests a space whose first
terminal is in a worktree under the space holding that repo's checkout;
the home tab keeps it a top-level space of its own.

**Sessions write to each other** without the tower in between: a session
that runs `tower queue <address> "<message>"` sends a message, not a task
(the same queue: it waits for a busy receiver and arrives once, with the
sender's name on it). `tower thread [<space>]` lists what a space's
sessions wrote, and the space's view shows the latest.

**Every PR gets a reviewer.** When a session of a space opens a PR (its
turn prints the link), the tower opens one reviewer session for it: same
space, repo and account, named `<space>-review-<repo>-<n>`, in a checkout
of its own detached at the PR's head
(`.tower-worktrees/<space>/review-<repo>-<n>`, where it may read and comment
but never push, merge or edit). A PR in another repo than its session works
in gets its checkout from that repo's clone under `~/Work`
(`HERDER_TOWER_PROJECTS` for other roots), up to four folders deep, found by
its remotes whatever its folder is called (the PR's head and its base branch
are fetched there, nothing else of it changes); with no clone there, the
reviewer reads the PR with `gh` from a folder of its own. It looks for
**critical issues only**
(wrong behaviour against the goal, a crash, security, data loss, a build or
test failure, a contract broken with another repo; never style or nits),
posts each as a `Critical:` comment on the PR, messages the PR's session
itself, and reports to the tower (`tower review report`). The tower passes
nothing between them: it sends the PR's session one short note per round
(who the reviewer is, and to fix, push, answer the threads and tell it),
shows the review on the PR's chip and the merge card ("Reviewing…",
"Review: 2 critical, round 2", "Review: agreed"), and after three rounds
without agreement puts it to you as one decision ("Side with the owner",
"Side with the reviewer", "I'll look"), whose answer goes to both. Merging
stays yours: a review that isn't agreed is said on the merge card, never
in the way. Agreed, the PR merged or closed, the space closed or its
review turned off, the reviewer ends; the record stays (`tower review`).

**Every PR has a review score.** A plan says what its pull requests will
look like before anything opens: one entry per PR (its repo, into dev
first, its title, what it changes, roughly which files), each scored
**Needs review** (a database migration, a breaking change, or anything on
the escalate list: secrets, infrastructure, deploys, auth, deleting data,
money, new dependencies, security) or **Low risk**, with why. The real PR
carries its prediction's score, read again on its own files, on its row of
the merge card. With **auto-merge** on (Settings → Pull requests, `tower
automerge on`; off unless you turn it on) the tower merges a low-risk PR
into dev itself once its checks pass and its reviewer found nothing. A
session that didn't say how it checked its PR is asked once, and the merge
card waits up to ten minutes for its answer;
anything that needs review, and every merge into main or prod, stays
yours.

**Every PR says how it is validated.** The plan gives each PR its checks
(what each shows, the exact test, command or live step, the evidence it
produces) and the edge cases each check covers, shown beside its score. The
PR's session reports each check with its evidence (`tower validate`); what
it doesn't report counts as not run. A PR whose planned checks haven't all
passed is never merged by the tower, and its merge card says which are
missing. A PR found before the planner predicted it (a follow-up opened
while the plan is revised) takes the prediction a later revision adds for
it, when that prediction's words name it (`web #11`) and its title fits; a
prediction another PR has is never given to a second one. A PR that took
the wrong prediction says which it is: `tower validate <pr> --predicted
p3:2` (one another PR has is refused; `tower plan remap <plan> <n> <pr>`
moves it).

**Every PR is checked for what it breaks.** The tower reads each PR's diff,
finds what it removes, renames or changes that others use (functions,
API routes and fields, DB columns, events, config keys, shared types) and
searches every repo under ~/Work for who uses them. Anything it would break
makes it "Needs review: a breaking change", with a warning that names what
breaks and who uses it (repo, file, function); the reviewer checks the
dependents' builds and tests too. Nothing depends on it: it says so.

**Every space has a release track.** Per repo, each of its PRs open,
merged into dev, on dev (deployed) or on prod, with when, and each release
to prod (dev into main) with what it carried, worked out from GitHub:
"On main since 14:20: #829, #830", "On dev, not on main: #831". It is on
the space's view, its row in the sidebar, the phone and `tower releases`.
It is on for every space; New space's **Review its PRs** switch (`tower
launch --no-review`), the space's own **Review PRs** switch and `tower
space review <space> off` turn it off.

### After a restart

The tower remembers every open space and its sessions. When the Mac (or
Herdr) restarts, Herdr keeps each terminal but loses the agent in it. Once
Herdr's window is back, the tower puts one card in your queue: "7 sessions
in 3 spaces closed when the Mac or Herdr restarted. Reopen them where they
were, with their conversations?", with **Reopen all**, **Only <space>**
and **Forget them**. Reopening resumes each session's own conversation on
its own account, in the terminal Herdr kept for it (else a new tab, else
the space made again), with its worktree and port. It also starts the
tower's own brain if that's down. A session you quit, or a space you
closed, isn't offered back. `tower reopen` lists what is waiting, `tower
reopen go [<space>]` puts it back, and `tower reopen forget` lets it go.

### When the disk gets full

A full disk stops the tower, its queue and every session's work, so the
daemon looks once a minute at the room left on the disk its state lies on
(one system call; no folder is walked for it). `[disk]` in config.toml says
from when on something follows, in GB as `df -h` counts them; 0 switches one
off:

```toml
[disk]
note_under_gb = 20   # each space's tower hears of its sessions' biggest folders, once
hold_under_gb = 10   # no session, reviewer or bug space opens by itself
card_under_gb = 5    # you get one card (earlier when a PR has waited 30 minutes for its reviewer)
```

- **The note.** Only then are folders measured: in the background, at low
  priority, for at most two minutes. Build folders (`target`, `.next`,
  `build`, `dist`, … that git ignores or that mark themselves as a cache) in
  the checkouts the sessions work in, in the other worktrees of those repos,
  and the sessions' scratchpads, from 1 GB up. Each folder is told to one
  tower, with the sessions that work there. Where none does, it says what is
  known: the space it was made for, or the PR its branch belongs to. The
  tower asks the sessions to clear their own. What sessions that have ended
  left in their scratchpads is counted too, each from 1 GB up and all of them
  together; clearing it is up to you, and the card has it once the disk is
  almost full. (Not the whole folder they are in: running sessions have theirs
  in it too, and both the note and the card say so.) What somebody may still
  need isn't called left over: the files of a session you can still reopen, of
  a Claude Code outside the tower, of a conversation whose copy still runs, or
  a folder another session works in. A folder that takes long is measured
  again after the others, and what isn't measured in time is named as such;
  the next time those and the new ones come first, then what has grown. That
  no folder is big is only said when every one of these was found and
  measured. A session's builds outside a git checkout aren't looked at. A note
  no tower can take just then goes out later. `node_modules` isn't counted:
  most of it is usually shared with a store, so clearing it frees less than it
  seems to weigh.
- **What waits.** `tower start`, `launch`, `dispatch` and `plan new`, run by a
  tower or a session, are refused with why, before anything is made. With
  `--force` they open it anyway: only for your own wish to have it now. What
  you press on the Mac or the phone, or type in a shell of your own, opens,
  in a bug space too (its own room and memory count there as before). A
  reviewer waits under its review, a bug space in its line, a planner for
  new findings with them, and a start that waits for another
  task in the queue: once it could go, its space's tower hears of it one
  time, and `tower queue force <id>` opens it when you want it now. Each
  opens by itself once there is room.
- **The card** closes by itself. It is one card, and it comes before 5 GB
  once a PR has waited 30 minutes for its reviewer because of the disk: it
  says how many PRs wait. Those aren't told one by one. More of them, or
  less than 5 GB, change its words. If you had put it away by then, it comes
  back once when the disk is almost full.

A stretch of little room ends a tenth above its limit (22 GB for the note),
so a disk that swings around it isn't told of again and again, and a restart
of the daemon doesn't tell it twice (`disk.json`). The tower deletes nothing
itself. `HERDER_TOWER_DISK_FREE` stands in for the disk (`8.5`, or `@<file>`
with the number in it).

**Its own files survive a full disk.** Everything the tower keeps is written
beside and swapped in (`crate::save`): one that can't be written leaves the
old one whole. One you closed (`chmod a-w`) stays as it is, and a link stays
a link, also to a file that isn't there yet. A line of a record (`history.jsonl`) the disk had no room for
is lost, the ones before and after it aren't.

### A tower per space, and the model they run on

Each open space with a live agent session has a tower of its own beside
the main one: a hidden Herdr terminal named `tower-<space>` (the space's
name in lower case, dashes for the rest; `tower show tower-<space>` puts
it in a tab), run in `~/.config/herder-tower/brains/<space>/`. Its
instructions are the main tower's (the same core and behaviors) and a part
about its space only: its goal and what counts as done, its sessions, its
requests, how to read its thread, and the rule that it handles that space
and hands anything that crosses spaces to the main tower (`tower queue
tower "…"`).

- The voice starts it with the space's first live session and stops it
  when the space is closed (`tower space close` ends it first), archived,
  gone from Herdr, or has had no live session for three minutes. One that
  dies is started again, each time later (15 s, 30 s, 1 min, … up to 10
  min). A space's own is only started while the main brain runs.
- **After a restart of the Mac** Herdr may bring a terminal back with only a
  shell in it, under the name it had. That is no tower: nothing is typed
  there, and `tower status` says `absent`. The voice starts the program
  again in that same terminal, the main tower first, then the spaces' own
  and the planners that have something to do, wait for your word or have
  something in their queue, your answers for instance. A planner goes on
  with its own conversation, the whole of it (not a summary); if Claude
  Code doesn't have that any more, a new one starts there with the plan as
  it stands, and the main tower hears so. What waits in its queue goes in
  either way. It starts none twice, and none over what you run in that
  shell, a stopped program (ctrl+z) included: that is looked at again every
  minute, and once it is over they come back. It types only at the shell's
  empty prompt: one whose profile still runs, that is in a loop or waits for
  a line or a key of yours, or in which somebody types is left alone and
  looked at again, and after three minutes the card says so. A prompt counts
  as empty when nobody typed in that shell since it began, or when it looks
  as it did then. With any doubt nothing is pressed, no ctrl+c either: the
  card says that something of yours may stand there, and its button starts
  the tower or the planner over it (a line at the prompt is thrown away
  then, never run; what runs there is never touched). That is always so in
  a zsh with little or no profile and in bash, which read their terminal
  once as they begin. A plain `sh` is never seen at its prompt.
  Notes, reports and your own words meant for it meanwhile are kept, and go
  in once it runs, in their order, once; your words say when you said them.
  Notes older than a day are dropped, your words never, also where they
  stand in a note: your answer to a card whose session is gone, a question
  you asked on one. When no tower comes for those in ten minutes, you hear
  that they wait. A request can be taken back until it is typed; taken back
  as it goes in, its tower is stopped. If the voice itself is stopped while
  it types one, the next start looks at the transcript of that conversation:
  what is in isn't typed again, and what surely isn't goes in. Where nobody
  can tell, a note of the tower's own goes in again, with the remark that it
  may be there already; your own words don't. A card shows them to you, with
  "Send it again" and "Leave it". A tower that is only just starting has
  its program in front but no status yet: it gets them a moment later. When
  one doesn't start after three tries, or waits in its start for three minutes, one card says so, and
  goes once they all run. At its start the tower answers only whether it
  trusts its own folder, and that a planner's long conversation goes on
  whole. Any other question is yours: nothing is pressed, what is meant for
  that one waits, and the card says what it asks. A tower you stopped (`tower down`, or by ending
  its terminal) stays off.
- What it gets: the notes about its space's sessions (their finishes,
  their questions, the queue's and the agenda's news), what those
  sessions write to "the tower", and what you type in that space's view
  (`tower ask --space <space> "…"`). Its answer to you shows in that
  view and is spoken like the main tower's; what it does on a note is
  written down. The main tower gets everything else, and whatever a
  space's tower can't take right now (it is starting, or waits on its own
  screen): nothing is dropped.
- `[brains] per_space = false` in config.toml keeps one brain for
  everything. `tower status` lists the brains that run (`brains`), and
  each space in `tower missions` says whether it has its own (`tower`).

**The model.** Every tower brain (the main one and each space's) is
started on one model and effort, chosen in the full window's Settings
("Tower's model") or with `tower model`:

```sh
tower model                                  # the setting, what each running brain was started with, whether a restart is needed
tower model claude-fable-5-2 --effort high   # claude-fable-5-2, claude-opus-5-6, claude-opus-5-5, claude-sonnet-5-5, claude-haiku-5-5, or any name the program takes
tower model --effort xhigh                   # low | medium | high | xhigh | max
tower model claude-sonnet-5-5 --restart      # ... and restart the brains now (each starts a new conversation)
```

It is kept in config.toml as `[brains] model` and `effort`; with neither
there, a brain runs on `claude-opus-5-5` at `high` effort. It goes in as
`claude --model <model> --effort <level>` when a brain starts, for that
session only: the tower never types `/model` or `/effort` into a brain
(that would change your account's default) and sets nothing in its
environment, so a change applies when a brain restarts (`tower model
--restart`, the button in Settings, `tower restart --brain`). If your
`claude_args` name `--model` or `--effort` themselves, those win and
`tower model` says so. With `brain = "codex"` the model comes from
`codex_model`, `codex_effort` and `codex_args`, and `tower model` only
reports that. (A config.toml from before this that still has `claude_model`
or `claude_effort` keeps what those say until `[brains]` says otherwise.)

**The sessions' model.** Every Claude session the tower opens has a setting
of its own, apart from the brains': `tower start`, `tower launch`, `tower
dispatch`, reviewers, bug spaces' sessions and the planner start on Opus 5.6
at `xhigh` effort unless you choose otherwise, in Settings ("Sessions'
model", beside "Tower's model") or with `tower session-model`:

```sh
tower session-model                                   # the setting
tower session-model claude-fable-5-2 --effort high    # for every session started from now on
tower session-model default --effort default          # each account's own model and effort
tower start --model sonnet --effort low --name x "…"  # this one only (tower launch takes both too)
```

It is `[sessions] model` and `effort` in config.toml, and goes in as `claude
--model <model> --effort <level>` when the session starts, for that session
only: `/model` and `/effort` are never typed into one, and no account's
default changes. One that runs keeps what it was started on, also when the
tower resumes it or moves it to another account. In a dispatch, a task's
`"model"` and `"effort"` are for the new session it gets: with a
`"session"` that runs already they are refused.

### Claude accounts

The tower knows nothing about your accounts itself: it asks the
claude-accounts mod (the `cca` command, in the Herdr header) each time.
`cca --porcelain` lists the accounts, the first being the default (cca's
`default`: `~/.claude`, with `CLAUDE_CONFIG_DIR` unset). `cca --porcelain
<pid>` names the account a running `claude` uses, from the
`CLAUDE_CONFIG_DIR` in its environment. Add an account with `cca add <name>`
and the tower can use it straight away.

```sh
tower accounts                      # the accounts cca knows; * is the default; their MCP servers under each
tower start --name fix-login --cwd ~/w/app "look at the login bug"
tower start --account <name> --name fix-login --cwd ~/w/app "..."
tower start --on vps --name x "..." # uses cca on that machine, if it has it
tower start --space ticket --name x "..."  # in the space whose name has "ticket" in it
tower start --space sandbox --cwd sandbox --account second --name x "..."  # makes the space, picks ~/Work/eyz/eyzflow-sandbox
tower project the sandbox project   # the folder a project's name means, and what else came close
```

`tower start` runs `hc run --bg --outlive-parent ... -- cca <account> -n
<name> "<task>"`: cca sets (or unsets) `CLAUDE_CONFIG_DIR` and `CCA_ACCOUNT`
and starts claude. It records a job in the history with the account, and
watches the session (`--no-watch` not to). `--space <name>` puts it in a new
tab of that Herdr space (its whole name or a part of it), through Herdr's
`tab.new`, running the same `cca` command; the window stays on the space it
showed. Opening a session never stops to ask: a space no one has yet is made
(Herdr's `space.new`, the session as its first tab; `space_made` in the
output), and of several matching spaces the closest is taken; `--new-space` makes
one unless a space has exactly that name. A `--cwd` that
isn't a folder is a project's name ("sandbox", or a guessed path): the tower
takes the best-matching folder under `~/Work` and one level below
(`HERDER_TOWER_PROJECTS` for other roots), preferring a project's own
checkout over a `wt-…` worktree copy, and says what it took in `chose`.
`--account` takes a name, part of one, or a place ("second"). Without
`--space` it goes to the space of whoever runs it: a space's own tower's
space (`tower-<space>`), a session's own space, or the space the main tower's
request names in front ("In support: …"); `tower dispatch` gives its tasks
that space too, and `tower launch` run by a space's tower with no `--name`
joins its space, leaving the space's goal as it is (a finding spun out still
opens a new space: it names it). Only when no space is known that way does it
get a tab in the space the window shows. Either way it says which
space the session went to, and why (`space_why`). An account cca doesn't
know is an error that lists the ones it does. Without the mod, sessions start
as plain `claude` and accounts show as unknown.

A session `tower start` starts
here outside a space's tab (`hc run`) runs in the user's login, interactive
shell (`$SHELL -lic 'exec "$@"'`), as Herdr runs a tab's agent, so it has the
PATH the user's own terminals have (nvm's `node` for its hooks, Homebrew, bun),
not only the terminal server's. The towers themselves (`tower`,
`tower-<space>`) and the planner start the same way; a tower still running
from before (its terminal runs its program itself) is started again once,
the new way, by the daemon the next time it is idle, never in a turn (it
starts a new conversation, as `tower restart --brain` does).

A session whose conversation is resumed in another terminal (moved to
another space's tab, put back after a restart) is the same session: when
its hooks report the start of a conversation (session id) last seen in a
terminal that is gone, the daemon gives the new terminal the old one's open
PRs, their reviews and its open decisions (`[sessions] tN goes on with
tM's conversation` in its log). For that, a gone session's decisions and a
review whose PR's session is gone wait three minutes before they end.

A bug found off a space's goal and spun out (`tower finding published`)
opens a space named after the one it was found in (`support › bug-x`),
placed right after it in Herdr's list, and linked to it: its mission keeps
`spun_from`, which the missions and its own tower's instructions show. One
found in a bug space is named after the space the line began in, never the
whole chain (`support › bug-y`, not `support › bug-x › bug-y`); `spun_from`
still says the bug space it was found in.
Herdr has no fork of a space; this is the closest it allows. A finding from
a muted space isn't said.

**Bug spaces wait in line.** Bug work has two caps and a memory guard,
all in `[findings]`, and every way bug work starts goes through them:

- **Spaces.** At most `max_open_spaces` (4 by default; 0: no cap) bug
  spaces at once, those opening counted. A bug space holds its place while
  it is open (not quiet, ready, closed or archived) or while any of its
  Claude processes still runs: a ready space whose session lives keeps its
  place, so a note or the user's words waking it never put the count over
  the cap.
- **Claude processes.** At most `max_bug_sessions` (12 by default; 0: no
  cap) Claude processes for bug work: each bug space's sessions, its own
  tower and its reviewers (by the reviews book), each space counted as at
  least 3 (its session, tower and reviewer to come: about 1.1 GB, and 0.5 GB
  more for the reviewer, on an M-series Mac). A new space opens only with
  room for its 3. A space's tower or reviewer within its 3 never waits for
  room (no review, no merge, no space closing: a deadlock); past them (a
  fourth process: a second session, a fix session) it does. `[findings]
  max_open_sessions` (0, off) is a cap on every live session on the Mac.
- **Memory.** Nothing new starts for bug work (no space, session, reviewer
  or tower) while macOS reports memory pressure at `memory` or worse
  (`"warning"` by default, `"critical"`, `"off"`), while less than
  `min_free_percent` of the RAM is free (15 by default: macOS's "memory free
  percentage", `kern.memorystatus_level`), or while `max_swap_gb` of swap is
  in use (8 by default) and under twice that floor is free (swap alone
  doesn't hold: macOS keeps pages in swap long after the pressure is gone).
  When memory stays tight `stop_idle_towers_after_s` (120 s; 0: never), the
  own towers of bug spaces whose sessions and tower are idle stop, and start
  again once it eases (their questions go to the main tower meanwhile).
  `HERDER_TOWER_MEMORY="pressure=warning,free=8,swap=12,ram=64"` stands in
  for macOS (tests, live checks).
- **The disk.** Nor while it has less than `[disk] hold_under_gb` left (see
  [When the disk gets full](#when-the-disk-gets-full)). No tower is stopped
  for that: it would free nothing.
- **Herdr.** Nor while Herdr's window doesn't answer.

The paths: `tower finding published` and the daemon's next both wait in
line; a bug space's own tower waits (`brains`); its PR's reviewer waits
under review (`waits` in `reviews.json`, its chip "Review waits to open:
…", never ended for not having opened, opened by the sweep once there is
room); `tower start --space <bug space>` (a fix session, a helper, the
user) is refused with why unless `--force`. A re-filed finding of a closed
space is a new finding and waits like any other. `tower launch` opens no
bug space (no finding behind it, nothing counts it), and a restart's
reopen offer is the user's to press.

A finding published while they are full doesn't open its space, nor does
one published while others wait (first come, first opened): it waits in
line (`queued` in `findings.json`, kept across restarts with everything its
space needs: its id, title, write-up file, Artifact link, repo, places,
repro, evidence, the space it was found in and its finder), with no space
and no tower of its own. Its finder is told to note it and carry on (with
its number in line) only while it is in a turn: an idle one isn't woken
for it (a turn in a ready bug space is bug work again); the record has it.
A repeat of it joins it there. When a bug space closes, or goes quiet or
ready with nothing of it left running, or is archived (or a cap is
raised), the daemon opens the first in line, once there has been room for
40 s, one a look: the same goal, worktree and handoff as `published`, its
session given the write-up (word for word what it would have got at once)
and the link, its finder and whoever found it again told where it went, the
user told once. A space that doesn't open leaves nothing behind (see below)
and puts its finding in line, last, with why, its finder told to carry on,
as if it had been full: a publish never falls back to a draft. After three
such tries it waits for the user (`bump`), and the others go ahead of it.

**A launch that opens no session keeps nothing.** When none of a launch's
sessions opens (Herdr's window hung, say), the space it made is taken back:
its mission and goal (a goal it had before comes back), its request, and
the worktrees made for it, each taken away when nothing on it would be lost
(no change and no commit only there) with the branch made with it. `tower
start` takes back the fresh worktree it made the same way when its session
doesn't open. The receipt says `"kept": false` and what was taken back.

**A bug space closes by itself once its fix is merged.** With `[findings]
close_when_merged` (on by default), the daemon closes a finding's bug space
as `tower space close` does, never forced: its sessions, its reviewer and
its own tower end, its clean worktrees go (their branches stay), and a
worktree with work in it (a change, or a commit on no remote and no other
branch) is kept. It does so when every PR of the space (filed under it, or
made by one of its sessions) is merged into dev (`dev`, `develop` or
`development`), there is at least one, and none is open; and nothing there
works or waits on the user: no session working, blocked or starting, no
job left running, no instruction waiting to be sent, no card open for the
user (held ones too), no task in flight, and its own tower not in a turn. A PR closed without a merge holds the
space, as one merged into another branch does. Only a bug space: the space a
finding was spun out to (`findings.json` says so), never a standing one, nor
one closed, archived or closing; a space merely named like one is never
closed. It closes once it has stayed so for a minute (a session told of
the merge reads idle for a moment before its turn starts), one a look. A
merge looks at once; every look (each 20 s) looks at every bug space too,
so one merged while the daemon was down closes as well. The daemon's log
says what holds each (once, when it changes) and what a close ended,
removed and kept; the record says it (`fixed`). Its place in the line goes
to the next finding.

```
tower finding merged         # each bug space: does it close (its fix is merged), or what holds it
tower finding queue          # or `tower findings`: the room, and what waits, numbered
tower finding bump f12       # first in line (a dropped one comes back in)
tower finding drop f12       # out of the line: its space never opens
tower finding next           # opens the first now, if there is room
tower finding pause          # no bug space opens by itself (those at work go on), nor for one published now
tower finding play           # opens them again: the first at the next look, when the caps allow
tower finding cap 4 --bug-sessions 12  # the caps (config.toml [findings]); --sessions: all live sessions
tower finding cap --memory critical    # wait only for critical memory pressure (warning|critical|off)
tower finding cap --free-percent 15    # and while under 15% of the RAM is free (0: off)
tower finding cap --swap-gb 8          # and while 8 GB of swap is in use and under 30% free (0: off)
```

`tower missions`, the state's `missions.findings` (the panel's All view and
Settings, the phone) and `GET /v1/findings/queue` carry the line: the
spaces holding their place, the Claude processes counted (`sessions`, of
`session_cap`) and running (`processes`, `per_space`), and what macOS says
(`memory`: pressure, free share and GB, swap, `tight`), and whether the
user paused it (`paused`, since `paused_at`; `room_full`: what still holds
it after Play). The panel's and the phone's Pause and Play do as `tower
finding pause|play`; while it is paused, `full` says so first.

#### MCP servers by account

Each account has MCP servers of its own, and they differ: its claude.ai
connectors (Claude Docs, Figma…), its plugins' servers (each signed in, or
not, per account) and its local ones (`mcpServers` in its `.claude.json`,
in every folder or in one project only). The tower reads them for every
account cca lists (`src/mcps.rs`):

- **Its files.** cca says the account's profile folder (the tower runs cca
  with a stand-in `claude` that only prints its `CLAUDE_CONFIG_DIR`), and
  the tower reads its `.claude.json`, the plugins its `settings.json` has
  on (their `.mcp.json` or `plugin.json`), and `mcp-needs-auth-cache.json`.
- **Claude Code's word.** `cca <account> mcp list`, in your login shell,
  from your home folder: each server connected, needing sign-in, or
  failing. It is what counts. When it doesn't answer, the last answer
  stands, and `tower accounts` says how old it is and why.
- **Kept fresh.** In `~/.local/state/herder-tower/mcps.json`; the daemon
  reads them again every 10 minutes, and a command that finds them older
  than 25 minutes reads them itself. `--refresh` reads them now.

Only a connected server counts as one an account has; one that needs
sign-in is listed apart. A project's own server counts only in that folder.

```sh
tower accounts                       # each account, with its MCP servers under it
tower accounts mcp [orca] [--refresh]    # every server: where it comes from, its state, its URL or command
tower start --needs-mcp sentry --name s "look at the crash"   # on an account that has Sentry connected
tower launch --needs-mcp figma "Build the new header"
```

**Where a task that needs one goes.** Its needs are what `--needs-mcp`
names (repeat it, or `sentry,youtrack`) and the services its words name
(YouTrack, Figma, Sentry, Stripe, Vercel, Notion, Slack…, and every
connector's and plugin's own name; a word that is also plain English only
counts through the flag). `tower start` and `tower launch` then take the
first account with usage left that has them all connected, else the one
with the most, else the one they'd have taken anyway, and say which and
why in `account_why` ("the only account with Sentry connected (Sentry:
connected on orca; needs sign-in on default)"). What the account they run
on lacks is said in `chose` / the receipt's `mcp_notes`: "no account has
YouTrack (neither default nor orca), so it runs on default without it".
`--account` always wins (it is told what it lacks); a setup's own account
stays when it has them. `tower dispatch` takes `"needs_mcp": ["sentry"]`
(or one name) on a task: a new session gets it through `tower start`, and
the session in the task's project is passed over for a new one, in a
worktree of its own, when its account lacks one another account has. A
need only the instruction's words name is said beside the task, never more.

The brains are told: their instructions end with each account's servers
(written again when they change), and when your words name a service the
radar line adds what the accounts have of it (`[mcp] Sentry: connected on
orca; needs sign-in on default`).

Every Claude session on this Mac carries its account: `tower agents`,
`tower spaces`, `tower history` and jobs, and the `agents` in the daemon's
`state.json` (which the orb's windows read). It's the account's name as cca has it, or
`null` for Codex, other machines, and sessions it can't tell. A process's
account never changes, so it's looked up once per pid and kept in
`~/.local/state/herder-tower/accounts.json`.

#### A session using a browser

While a session drives a browser, the tower says so: "using Chrome:
sooner.de, since 04:00" on the radar line, in `tower agents`, in a space's
and a session's view on the Mac, and on the phone (`src/browsers.rs`). It
knows the browser by the tool's MCP server (`mcp__claude-in-chrome__…` is
the user's Chrome; Claude_Browser the built-in one; Playwright, Puppeteer,
Chrome DevTools, agent-browser), its site by the URLs a call names or its
result shows, and a headless browser by the processes a session's shells
run. It reads the session's transcript every 15 s, and a PreToolUse hook on
browser tools only (`tower hooks install`) tells it at once, for sessions
started after the hook. Cleared 90 s after the last call. Two sessions in
the user's own Chrome (or built-in browser) at once can take each other's
tabs: each says with whom, and the tower is told once.

#### How a working session's turn goes

While a session works, the tower says how its turn goes: "step 3 of 7:
running the test suite · 14 min in · last update 1 min ago" on the radar
line, in `tower agents` and `tower progress`, in a space's session rows and a
session's view on the Mac (amber once its transcript has been quiet 10 min),
and on the phone (`src/progress.rs`). It reads the session's transcript
every 15 s: its task list (Claude Code's TaskCreate/TaskUpdate, or the older
TodoWrite) for step N of M and the item at work, the call at work and for
how long, when the turn started, its last write, its latest words, and a
background job's own progress. Claude Code gives current models a task list
only with `CLAUDE_CODE_ENABLE_TODO_TOOLS=1`, so the tower starts the Claude
sessions it opens with it (`tower start`, a space's sessions, and those it
reopens after a restart or moves to another account; never its own brains):
`env CLAUDE_CODE_ENABLE_TODO_TOOLS=1 cca <account> …`. `[sessions]
todo_tools = false` in config.toml (`tower todo-tools off`, or Sessions in
the panel's Settings) turns that off, for sessions started from then on.
Without a task list, the line is the call at work, else its latest words.

Claude Code turns its advisor off on 5 January 2027, and from then on the
tower starts sessions without `--advisor`. To keep it, start the tower with
Claude Code's own switch, `CLAUDE_CODE_ENABLE_DEPRECATED_ADVISOR=1`, in its
environment: the tower passes it on to every session it opens, reopens or
moves, and to its own terminals.

`tower progress <session> [question]` (and How is it going? in a session's
view, and the phone) asks the session itself without stopping it. A working
Claude Code session gets the question as its own `/btw` side question: the
daemon types it (as itself: typed as a session's message, `<hc from=…>`, it
would be a queued prompt, not a command), reads the answer off its panel, and
closes the panel with one Esc, pressed only while exactly that panel stands at
the bottom of the screen (Esc on a working session without it would stop its
turn). Nothing of it enters the session's conversation. The tower keeps the
question until its panel is closed (`side-questions.json`,
`src/daemon/aside.rs`): an answer that comes after the 90 s goes to the session
that asked as a note, and into the record; after ten minutes, or when
something of the session's waits behind the panel, or an instruction is to go
in, the panel is closed all the same. The Esc is noted before it is pressed
and never pressed twice; a screen that can't be read changes nothing.

Newer versions of Claude Code (seen from 2.1.353 on, not for everybody) have a
side chat instead: right of the session behind a border, or in a frame over the
input box when the window is narrow. Every side question goes into the same
one, it stays until somebody closes it, and after a question what is typed goes
into the chat, not into the session. Its last line says which of the two it is:
"esc to go back" or "esc to stop" is the chat, "ctrl+x tab to type here" is the
session. The tower never presses Esc for it: that doesn't close it, and stops
the turn when the typing is the session's. It closes the chat with `ctrl+x x`,
which does nothing unless the typing is in the chat; when it isn't, `ctrl+x tab`
goes first, and only while the session is at rest. It closes only a chat in
which every question is the tower's own and nothing is half typed; when it goes
on under what shows of it, only its transcript can say so. One that
can't be closed now stays, with a line in the record, and is tried again every
half a minute; nobody is asked about it. A chat of the tower's that an earlier
version left open is closed the same way after a start. Where a side chat of
the user's own is open, also a hidden one, the tower asks nothing in it: the
question is answered from the transcript.

A panel is never a card or an alert, and nothing is typed under it: one of the
user's own is left alone, and what is to go in waits until it is closed, an
answer of the user's too, also one to a session at rest. The same holds for a
side chat while it has the typing; while the session has it, nothing waits, and
the session may restart on an update, but not while an answer is written in the
chat or the chat goes on under what shows. Something that looks like a side chat but
says neither is never taken for a free way: nothing is typed, and the reason is
said. Only when a request of the session's waited behind one for two minutes is
there a card that says so (behind something half typed in a side chat too:
`ctrl+x tab` there shows it). When instructions wait that long, the brain gets
one note, and `tower queue list` says why they wait.

Any other session, or one whose answer doesn't show within 90 s, is answered
from its transcript, and says why. The question and the answer go into the
history (`kind: progress`) and the session's thread. The brain asks this way
when the user asks how something is going.

#### A session with a job running

A session's turn can end while a job it started keeps running in the
background: a training run, a long script, which it watches with Claude
Code's Monitor or a background task. Its status says `done`; its work
doesn't. The daemon looks every 15 s (`src/running.rs`,
`src/daemon/running.rs`):

- **What it sees.** The shells a session's `claude` keeps after its turn
  (Claude Code runs each Bash call in one; those left are its background
  tasks and Monitors), what each runs and writes (`ps`, `lsof`), and the
  session's transcript, which names each task (its description, its
  command, its id: the shell's output file is `…/tasks/<id>.output`).
- **Job, server or watcher.** A Monitor, `tail -f` and `--watch` only
  watch. A process holding a listening port, or a dev-server command
  (`npm run dev`, `next dev`, `vite`, `uvicorn`, `python -m http.server`,
  `docker compose … up` without `-d`, `docker run` without `--rm` or `-d`,
  a `server`/`serve` script …), or a call whose description says it
  serves, watches or starts something (with no build, test, train,
  migrate, import … in it),
  is a server left running. Neither is a job; any other finite command is,
  once it has outlived the session's turn (seen running while the session
  is done or idle, at least 15 s in) or run for 2 minutes: a short helper a
  session runs in the background while it works is no job, and its end is
  nobody's news.
- **Progress.** Its newest write to a file it has open (its log), and
  whether it uses the CPU. Nothing written and no CPU for 30 min (only a finite or
  declared job; never a server; not one whose sibling job of the session is
  at work, which it waits on, nor one said to wait): possibly
  stuck, told once for as long as it runs
  (kept across restarts of the tower).
- **Named** by its call's description, else by its command without what
  only sets it up (`S=/tmp/x;`, `cd dir &&`).
- **Shown** as "running a job: <what>, since 01:21, last progress 01:42"
  on the radar line the brain gets, in `tower agents`, in a space's view
  on the Mac (and its space counts as at work), and on the phone (a
  mission's session's `job`, feature `jobs`).
- **The agenda** leaves the session's tasks alone while the job runs (a
  turn's end isn't the work's). When the job ends (its process is gone), or
  goes quiet, the tower is told (agenda news, and a line in the record), so
  the brain checks what it left.
- **Said by the session.** For a job the tower can't see (another machine,
  something started outside Claude Code's shells):

```
tower job-running start "Rebuild the search index" --pid 4242   # ends by itself when 4242 does
tower job-running progress "40% of the titles"
tower job-running end
tower job-running wait post-train --until "the last checkpoint" [--for 120] [--session t12r]   # no stuck check until then (6 h at most)
tower job-running look t12r       # what the tower sees under a session now (reads only)
```

#### When an account hits its usage limit

A session whose turn ends on its account's usage limit ("You've hit your
5-hour limit · resets 3pm", "You're out of usage credits") moves to
another account on its own, and so does a tower: the main one, each
space's own, the planner and the reviewers. Claude Code's StopFailure hook
tells the tower; a plain rate limit, which Claude Code waits out itself,
isn't one.

- **Where to.** The next account `cca` lists that has usage, the default
  first, then the others in order. An account the tower found out, one
  whose usage cca recorded at 100% (its `U` lines), and one not signed in
  are skipped. Of those left, the first that has connected every MCP
  server the session used (its transcript's `mcp__<server>__…` tool calls)
  that its own account had connected goes first; when none has them all,
  the one that loses the fewest, and the move says what it loses ("It used
  Sentry, which default doesn't have connected."), to you and to the
  session. A server neither account lists (a session's own, like Chrome)
  isn't counted. The account it left is out until its reset (from the
  message, else from cca's record, else for an hour), kept in
  `~/.local/state/herder-tower/failover.json`. Meanwhile sessions and
  towers that start without an account named start on the next one too.
- **The move happens in the session's own terminal.** Herdr keeps the
  terminal, the tower ends its `claude`, and the shell Herdr leaves runs
  `cd <folder> && exec cca <account> -n <name> <flags> --resume
  <session>`. The conversation goes on, with the same session id, model
  and effort. Its terminal stays the same, so its agenda tasks, the
  instructions queued for it, its watch and its cards stay with it. The
  agenda doesn't count the limit as a failure, and the queue holds what
  waits for it until it runs again.
- **What it was doing goes back in.** A session gets one note, ahead of
  anything queued for it: why it moved, and its last instruction. A tower
  gets its unfinished prompt again, as it was, so its answer still pairs
  with your request.
- **You're told once, in one line**, in the chat: "fix-login (sandbox)
  moved from the default account to orca: default hit its 5-hour limit
  (back at 15:00)."
- **Every account out.** Nothing moves. One decision says so and when the
  first account is back: "Every Claude account is out of usage: 2
  sessions wait (fix-login (sandbox), the sandbox tower). The first back
  is orca, at 15:00." It offers **Go on at 15:00** (the default) and
  **Leave them stopped**, and says what to do when you used a limit reset
  (`tower failover clear <account>`). The tower looks every 30 seconds. A
  session whose own account is back is told to carry on where it is, one
  that can move to another is moved, and the card follows what still waits.
- **Claude Code goes on by itself at the reset** ("Continue automatically
  at usage limit" in its /config, on unless turned off). Once the reset
  has come, a session whose screen says so ("Continuing automatically
  3pm", "continuing now"), or that already works, is told nothing: a note
  of the tower's would be a second turn. The latest such line on its
  screen decides: one that says it won't ("this task will not resume on
  its own", "Automatic continue cancelled", "your login changed or
  ended"), or a screen that says nothing of it, gets the tower's note as
  before. A tower waiting gets its note (the user's own request) whatever
  its screen says. An account back before its reset (below) has Claude
  Code still waiting for that time, so its sessions get the tower's note.
- **Paid usage credits don't bring it back.** An account that goes on with
  paid usage credits stays out for the tower until its real reset; only
  the session where you switched them on goes on. A turn that goes through
  on an account that is out looks the same with credits as after a limit
  reset, so by itself it proves nothing: no new session starts there, none
  is moved there, and those waiting for the account keep waiting. The
  session that went on waits no more, and isn't moved while it works.
  You're told once, in one line: "A turn of fix-login went through on the
  default account, which is out of usage until Sun 02:00. The tower can't
  tell a limit reset from paid usage credits, so nothing else goes there
  until then. If you used a limit reset, say so: tower failover clear
  default." That holds with credits on before the limit too, where no
  limit message comes: an account cca records at 100% gets no new session,
  and a project whose setup names it opens on one that has usage. With
  every account out, a new session goes where it waits for the reset, not
  where it may be paid. Where each may be paid, nothing opens by itself
  until the first is back: the same starts wait, in the same way, as when
  [the disk gets full](#when-the-disk-gets-full), and yours open.
- **Back before its reset: a limit reset.** Claude Code's limit resets
  refill an account's usage and keep its reset day, and cca keeps a
  window's highest percent until it resets. The tower takes the account
  back by itself when a turn went through on it and Claude Code's own count
  of the plan's usage (kept in the account's `.claude.json`), taken after
  the limit, has that window really lower: under 90%. Claude Code counts it
  anew only now and then, and a model's limit ("You've reached your Fable
  limit for this week") isn't among what the tower reads there, so a limit
  reset can go unnoticed. Then say so: `tower failover clear default`
  brings that account back at once, `tower failover clear` every one (while
  the accounts mod doesn't answer, only those the tower itself found out of
  usage, and it says so). New sessions start on it again, the sessions
  waiting for it go on at once, and the card goes when nothing waits. What cca recorded as
  spent then, and the window the limit named, read as not known ("–") and
  don't hold it out until they reset or that window hits its limit again
  (`cca ls` itself still shows the old percent). Sessions moved off it stay
  where they are. An account brought back that is really still out hits its
  limit with the next session sent there and is found out again; with
  credits on, that session is paid.

```sh
tower failover                          # each account: has usage, or out until when; what moved (and any MCP server it lost); what waits
tower failover move fix-login [--to orca]   # move one now (else to the next account with usage)
tower failover clear default            # you used a limit reset on it: it has usage again, and the waiting go on (none named: every account)
```

Claude Code drops a conversation's earlier thinking when it is resumed
under another organization ("Claude can't use thinking from another
organization"). The conversation itself goes on.

#### When Claude Code updates

The tower reads Claude Code from the outside: its hooks' payloads, its
dialogs on screen, its usage-limit messages, its transcripts, the flags it
starts it with. An update can change any of them without a word to the
tower. So when the newest installed Claude Code changes (a new folder in
`~/.local/share/claude/versions`), the daemon looks at what changed, and
tells you on one card which of the changes touch what the tower reads, so
they get fixed before they break it.

- **What the tower reads** is a table in the code (`TOUCH` in
  `src/claude_code.rs`): each surface (dialog footers, permission prompts,
  the usage-limit wording, login screens, hook events and fields, launch
  and resume flags, transcript fields, background jobs, the /btw panel, the
  status line's `rate_limits`, and what the tower does itself: going on at
  a limit's reset, sleep and wait loops), the file that reads it, and the
  strings that file matches, as they are written there. A test checks that
  each is still in its file.
- **Two sources.** The changelog (fetched from Claude Code's GitHub repo
  with a plain GET: no token, nothing of yours), its sections since the
  last version read; and the text of the new binary against the one before
  (its printable runs, as `strings` has them), because some changes never
  reach the changelog, and the changelog lags a release or so.
- **What matches.** Case-insensitive, on word boundaries. In the
  changelog, a line about another surface (`[VSCode]`, `Windows:`, a cloud
  runner…) is left out. In a binary only prose counts (three words or more
  around the match), only for what Claude Code shows or writes (not names
  of hooks, fields or flags: those changes are in the changelog), and only
  when its words next to the match are nowhere in the older binary as they
  are written: "Esc to cancel" turned "esc to cancel" is a change.
- **One card per version**, only when something matches: "Claude Code
  2.1.353: 12 changes may touch the tower". Its text counts them by surface,
  then lists each, most likely to break first (a changelog line that says
  "(breaking)" on top), with the surface and the file it touches. **Look into it** files a finding in the tower's own repo
  (`[claude_code] repo`, else the checkout the tower was built from): the
  main tower publishes it and a bug space opens for it, whose session
  checks each change against the code and opens a PR. **Dismiss** does
  nothing.
- **The first look** only notes the version installed: nothing is raised.
- **A changelog that lags** is read again every 6 hours until it has the
  version: its lines join the version's card while it is open, or come on
  a card of their own once it is answered or dismissed.
- **No model call.** Matching is plain text: an update costs you no usage.
  The watch looks every 10 minutes, on a background-priority thread; a
  version's binary is read once, when it is new (about 300 MB, a few
  seconds). `[claude_code] watch = false` turns it off. What it handled is
  kept in `~/.local/state/herder-tower/claude-code.json`.

```sh
tower claude-code                                   # the newest installed, and what the watch handled
tower claude-code changes                           # what the last update changed that may touch the tower (no card)
tower claude-code changes --since 2.1.341 --to 2.1.353    # a range (the binary of --since, or the newest older one installed)
tower claude-code changes --changelog ./CHANGELOG.md --json  # a copy of the changelog instead of fetching it; as JSON
```

#### Restarting sessions on an update

Claude Code installs an update beside the one a session runs, and says so
over the session's input box: "Update installed · /restart to apply".
`/restart` keeps the conversation, its name, model, effort and permission
mode, but turns ultracode off (that is on for one start only). The tower does
it for you, in every Claude Code session on this Mac:

- **When.** The session has been idle for five minutes, and nothing on its
  screen, in its hooks or from the tower happened in them. Text, a panel, a
  draft put aside or another permission mode start them anew. In the tab that
  Herdr shows it is thirty minutes, as someone may be reading there. No shell,
  job, agent or helper (`hc run`) of its own runs; its input box is there and empty, with no draft put
  aside (ctrl+s); no question or card about it waits for you, no answer or
  message is on its way to it, and it isn't moving to another account. Every
  one of these is asked twice, the second time once the session is held.
  "Update installed · Restart to update", without the slash (as with Remote
  Control connected), is another offer: such a session is left alone.
- **Held.** From then until it is over, what waits for it in the queue, an
  answer of yours and its agenda's checks wait, and go on afterwards.
- **How.** `/effort status` says its effort and whether ultracode is on, then
  `/restart`. Once it is back, the conversation, name, model, effort and
  permission mode are compared with what they were, and `/effort ultracode`
  turns ultracode on for that session only. No setting of the account changes.
- **Not as it was.** The tower resumes its conversation once with what it had,
  in the same terminal (or in a tab of its space, should the terminal be
  gone). If that doesn't do it: one card. It doesn't try that update there
  again. This ends the session's program, so the tower looks once more right
  before, and does it only for what nobody but the restart can have changed.
  A session started with `--dangerously-skip-permissions` that was in another
  mode comes back in that one, with the bypass only on offer.
- **You were there.** Once you typed, sent, answered or chose something after
  the restart, what is different is yours: it stays, and the record says so.
  Another conversation you opened there is left alone, and a session you ended
  stays ended, also at the new version's first question. Where the tower can't
  tell whether you ended it, it doesn't open it again; the record says how to.
  Ultracode waits until your text is sent or cleared, for up to
  half an hour, then for you (a card).
- **A question the new version comes up with** is yours, as any other;
  ultracode follows once it is answered. Two the tower answers itself, as
  Claude Code asks them only because it was started again and one answer
  leaves the session as it was: whether to go on from a summary or with the
  whole conversation (the whole), and whether a folder may be added again
  (yes, for exactly the folders it was started with, `--add-dir`).
- **Nothing goes in.** Something else may have hold of its terminal just
  then, so that the tower's typing hangs. Nothing changed; it tries again
  after 3, 5 and 10 minutes, then as below. After the third time in a row
  you get one card, "… stays on Claude Code 9.0.1 for now", with what to
  type yourself. It goes by itself once the session runs another version, is
  closed, the switch is off, or Claude Code says no (the record has that).
- **It says no.** Claude Code refuses while work of its own runs in the
  background, and in a few sessions it can't start again. Nothing changed
  then, and the tower asks again after half an hour, two, six and then every
  24 hours; not at all where the reason stays.
- **Left alone:** the towers' own terminals, the planner and the reviewers,
  Codex, other machines, a `/loop` that paces itself, while it waits for its
  next wake-up (a restart drops it), and a session with a prompt scheduled in
  it that hasn't come and wasn't deleted (`CronCreate`, or a `/loop` with a
  fixed interval), also one from before a `/clear`: whether `/restart` keeps
  those isn't known. Nor is a session restarted where that can't be told, as
  after a `/resume` inside it.
- One session at a time: while one waits for you, no other is restarted. One
  that went well is a line in the record (`tower history`), with no card and
  nothing said.

`[sessions] restart_on_update = false` in config.toml (`tower auto-restart
off`, or Settings) turns it off. What it is in the middle of is in
`~/.local/state/herder-tower/restarts.json`; a daemon that ends in between
goes on from there. The daemon's log says why a session with an update waits
(`[restart] t5 has a Claude Code update and waits: …`).

The model is put right only where one was picked in the session and nothing
answered since: only then does the transcript say for sure which one it was.
Else a difference is a word in the record (a model chosen with alt+p leaves
no trace, and `/restart` keeps it).

What `/restart` itself doesn't keep, and the tower doesn't put back: an
`--advisor` given on the command line (the one in Claude Code's settings
counts from then on). Where the tower has to resume a conversation, it also
lacks `--mcp-config`, `--allowedTools`, `--plugin-dir` and every folder after
the first of one `--add-dir`.

### Questions: answered for you, or with a tap

When a session asks something, the tower reads it as a **question set**:
a blocked session's dialog (Claude Code's tabbed questions, a plan or
permission prompt, a Codex approval) or a question at the end of a finished
turn ("Want me to open the PR, or wait?"). The brain recommends three
answers per question, the best first, and decides by the **90/10 rule**:
routine questions (naming, which of two reasonable ways, proceed, run the
tests, edits and commands inside the project, local commits) it answers
itself, once, with its first recommendation, and the record keeps an
"Answered for you" line; the rest (production deploys, pushes and merges to
shared branches, deleting, infrastructure, secrets, money, anything outside
the project or surprising) come to you as a card in the queue, and you hear one
sentence with what is asked and what the tower would pick. Production deploys, pushes, deletes,
infrastructure, secrets and money always come to you, whatever the brain
thinks. **Dev deploys** the tower starts itself (and the deploy label on a
PR into dev), unless a database migration would go out or you said to wait:
`tower deploys` shows it, `tower deploys wait "not until Monday"` keeps them
yours and `tower deploys go` gives them back (`--space` for one space).
After five same answers in a row to one kind of question, in any space, it
asks once: **Always do this?** A yes writes a behavior you can change or
remove; `tower scoring` lists them. Answer with a tap, your own words (typed or spoken, with files), and
the tower types it into the session for you, checking the screen after every
step and stopping on any surprise. `tower policy keep-moving` lets it answer
more, `ask-everything` none, `normal` is the default. The design, and what
has been tried live: [docs/questions.md](questions.md).

### Behaviors

How the tower works is a list of **behaviors** you can read and change:
how it talks, hands out and watches work, spaces, accounts, releases and
safety, which questions it answers for you, screenshots, browsers. Each is a
short rule with a one-line summary, on or off, in
`~/.config/herder-tower/behaviors/`; the brain's instructions are generated
from them (plus a fixed core with its tools). Change them in the full
window or on the phone, with `tower behavior …`, or just say it: "from now
on, always …", "change the screenshot behavior to …", "turn off …", "undo
that". Every change is logged and can be undone, and is kept in the record
with what changed. Details: [docs/behaviors.md](behaviors.md).

In the full window: Settings → **Open behaviors**. Each category is a
section and each behavior a card: its name,
its line, where it came from (built in, you, learned) and a switch. Tap one
for the whole rule, with Edit (Preview shows what changes before Save), Turn
off, Delete (asked twice) and Undo; **+ Add** writes a new one; the search
finds any word; the fixed core is folded away at the end, with the recent
changes. The input at the foot says "Tell the tower what to change…": type
or hold Control and say it, and the tower does it and answers in a line.

### Screenshots

Sessions show visual results in the tower: `tower screenshot shot.png
--caption "the new login page"` (several images at once; PNG, JPEG, WebP or
GIF up to 15 MB). The tower keeps a copy for 30 days and records it in its
history (kind `screenshot`, with the session, its account, its job), so it
appears in the full window and on the phone. `tower screenshots --last 5`
lists them. The brain asks sessions doing visual work to send one; the
instruction block for sessions is in
[docs/session-instructions.md](session-instructions.md).

In the full window, **Shots** is the gallery, newest first: each thumbnail
with its caption, the session and its account. The Record lists them too
(those a session sent together are one row). The tower can put screenshots
with its own message on the phone: `[shot:<id>]` or `[shots:<session>]` in
its reply shows that screenshot (or the session's latest ones, up to 4)
under the message there; the marker is never spoken or shown.
Click one to see it full size over the screen: it fits the screen, a click
shows it at 100% (scroll to look around), ← and → go through the others,
and Esc, ✕ or a click outside closes it. Thumbnails are made once, in the
background, the first time one is shown.

### The phone: Tower for Android

**Tower for Android** ([github.com/hasangilak/herdr-tower-android](https://github.com/hasangilak/herdr-tower-android),
`git@github.com:hasangilak/herdr-tower-android.git`) is the tower in your
pocket, over the local network. It has a chat with the tower,
spaces and their sessions (with their Claude accounts), running and finished
jobs, history, and the screenshots sessions send (a gallery and a full-size
viewer). It acts like the Mac's windows: ask (typed or dictated, with pictures
and files attached), answer what sessions ask (the question cards and their
recommendations), approve or refuse, focus a space, hush, bring a session on
screen on the Mac, read and change the tower's behaviors. The phone API has
the whole Quiet Tower as well, for the app to build on: the queue of
decisions (read, answered, dismissed, and an event the app can notify
from), every space as a mission (its goal, Follow and Mute, closing it),
the thread between a space's sessions, launching a space from a sentence,
asking a space's own tower, how much the tower tells you, and the model its
brains run on. And it can be
**the tower's voice**: you talk into the phone, the Mac transcribes with its
own Whisper, and the replies (and the "Okay.") play on the phone in the
tower's Kokoro voice. Each phone chooses where the replies to what *it*
sends are heard (**Replies: Phone | Mac**): on the phone, with the Mac
silent for them, or on the Mac.

To connect it:

1. `tower phone enable` (the phone API is off until you do).
2. Pair: in the full window, Settings → Phone → **Pair a phone** shows a
   QR code right there; or run `tower phone pair` in a terminal. Scan the
   QR in the app (or type the address and the 8-digit code; the code works
   once, for 5 minutes). The phone must be on the same Wi-Fi as the Mac, or
   both on Tailscale; both say which network that is.
3. `tower phone devices` lists paired phones (the networks each knows, and
   whether it can reach the tower where the Mac is now); `tower phone
   rename <id> "<name>"` renames one; `tower phone revoke <id|all>` forgets
   one at once.

It is HTTPS only, with a certificate the Mac makes for itself and the phone
pins (its fingerprint is in the QR); it listens only on the Mac's private LAN
address, and on its **Tailscale** address too while Tailscale runs, so the
phone reaches the tower from anywhere on your tailnet (never on `0.0.0.0`
or a public address); and every call needs the paired phone's token, which
the Mac keeps only as a hash. The QR carries every address (the LAN's
first, then the tailnet's, with the Mac's MagicDNS name), and the app tries
them in order. Tailscale is found through its CLI (Homebrew's, or the
standalone app's own) and looked at again every 20 s: start or stop it and
the tower follows. The LAN address is looked at as often: take the Mac from
home to the office and the tower listens on the new network within 20 s,
and a phone connected meanwhile (over Tailscale, say) is sent the new
address. A phone that wasn't finds the Mac by **Bonjour**: the tower
advertises itself on the network it is on (`_herdr-tower._tcp`, under the
Mac's name, with its certificate's fingerprint), and the app, when no
address it knows answers, looks for the one whose fingerprint it pinned
and connects there with the same pin and token, so one pairing works on
every network the two share (`[lan] bonjour = false` turns it off; mDNS
doesn't cross networks, so away from it, use Tailscale). Pairing again
from the same app install updates that phone instead of adding another. A network is told by the
Mac's address range (macOS keeps the Wi-Fi's name from apps), and can be
named once: `tower phone network name "Office"` (or "Name this network" in
Settings → Phone), kept under `[lan.networks]` in config.toml. `[lan] tailscale = "off"` in config.toml keeps it to the
LAN. `tower phone devices` and the pairing view say which addresses it
listens on and whether Tailscale is running or stopped. The API, the
pairing flow and the security model:
[docs/mobile-api.md](mobile-api.md).

The full window does the same without a terminal, in Settings' **Phone**
card: which network the Mac is on and its address (named in place; "found
by name on this network" while Bonjour advertises it there), whether
Tailscale runs (stopped: "Open Tailscale"), turning the API on or off, and
**Pair a phone**, which opens the QR code (and the code to type) in place
with its 5-minute countdown, a fresh one when it runs out, and what the
network asks of the phone; when a phone pairs, it says "Paired: <phone> on
<network>" (or "Paired again"). Below are the paired phones, each with how
it is connected now or when and where it was last seen, the networks it
knows, whether it can reach the tower here (if not: **Pair it here**),
Rename, Remove and **Replies: Phone | Mac**: where the tower's replies to
what that phone sends are heard. When the phones used in the last day can't
reach the tower on the network the Mac is on, and Tailscale isn't running,
both windows say once, quietly, "Phone: pair again on this network" under
their status; it opens that card.

What a phone does goes through the same functions as the Mac's windows and
the CLI: a decision answered on the phone goes where `tower answer` sends
it, and a goal set there is the one `tower space goal` sets. Launching and
closing a space answer the phone at once and report as they go. An app
checks `features` in `GET /v1/hello` for `quiet` before it uses any of it
(a tower from before answers as it always did). The calls, shapes, errors
and events are in [docs/mobile-api.md](mobile-api.md) ("The Quiet
Tower"), with every call run against a tower in
[docs/mobile-api-quiet-walkthrough.md](mobile-api-quiet-walkthrough.md);
how it was built is step 11 of [docs/quiet-tower.md](quiet-tower.md).

From a shell (or a Raycast/skhd hotkey outside Herdr):

```sh
tower talk | tower hush | tower mode handsfree
tower ask "what's waiting for me?"   # typed instead of spoken (run by a session: its own message)
tower ask --space sandbox "what's left here?"   # ... asked of that space's own tower (the main one when it has none)
tower say "hello"                    # speak anything
tower agents                         # every agent on every machine, with its account (JSON when piped)
tower accounts                       # the Claude accounts (from cca)
tower phone pair                     # pair the Android app (tower phone enable first); --json for the payload
tower phone devices                  # where the phone API listens (LAN, Tailscale), Tailscale running or stopped
tower screenshot shot.png --caption "…"  # show a visual result in the full window and on the phone
tower behavior list                  # how the tower works; add, edit, disable, remove, undo
tower questions                      # what sessions ask now; tower answer <id> --json '[…]', tower dismiss <id>
tower policy [normal|keep-moving|ask-everything]   # how much the tower answers for you
tower start --name n --cwd d "task"  # a new Claude session on an account (--account), watched; with --space of a space that has a goal, in that space's worktree of d (--no-worktree: in d itself)
tower launch "<goal>" [--setup <name>] [--name <space>] [--no-review] [--dry-run]   # open a space for a goal: a session per repo (named in its first line, or a project's), each in its worktree, the goal handed out; its PRs get a reviewer unless --no-review
tower launch "<ticket>" --draft [--adjust "<words>" --prior '<draft>']   # the brain drafts the space from the ticket; nothing opens
tower launch "<ticket>" --repo <dir> [--repo …] --name <space> --title "<goal>" [--done-when "<…>"] [--account <a>] [--setup <project>] [--plan <id>] [--review|--no-review]   # launch a draft as it was confirmed (with its plan)
tower plan new --form page|whiteboard --draft '<draft>' --ticket-file <f>   # the planner writes the draft's plan and publishes it as an artifact
tower plan say <id> "<words>" [--as user|planner]   # the chat about a plan: yours goes to the planner, the planner's is its answer
tower plan draft <id> --json-file <f> | published <id> --url <link> | failed <id> "<why>"   # what the planner reports
tower plan [show [<id>]] [--json] | list | close [<id>]   # the open plan (and its chat); close ends its planner
tower setups                         # the projects `tower launch` opens with; tower setup add "<name>" --account <a> [--about "<line>"] --repo "<dir>=<role>" [--repo …] [--was "<old>"], tower setup remove "<name>"
tower missions                       # every open space as a mission: goal, state, what needs you, sessions (worktree, port), requests
tower spaces [--all]                 # every space: focus, goal, state, unread news, sessions (--all: archived and closed ones too)
tower space goal <space> ["<goal>"] [--done-when "<…>"] [--by you]   # what a space is for and what counts as done (no goal: shows it; "": clears it)
tower space goal-request <space> "<words>" [--dry-run]   # weigh words as your request there: the goal follows when they add scope
tower space standing <space> on|off  # a space you keep: never ready, never closed by the tower, no worktrees
tower space report <space> "<text>"  # its closing report (the brain writes it when the space is ready)
tower space close <space> [--force]  # end its sessions, remove its clean worktrees, archive it
tower space follow|unfollow <space>  # its finished requests' receipts reach you as they land
tower space mute|unmute <space>      # what needs you there stays in its own view, off the orb's number
tower space review <space> on|off    # whether the PRs its sessions open get a reviewer session (on by default; off ends one that is open)
tower review [list] | show <pr> [--json]   # the PRs' reviews: who reviews which PR, its rounds, where it stands (reviews.json)
tower review report <pr> --critical <n> "…" | agree <pr> ["…"]   # the reviewer's word: a round's critical issues, or agreement (it ends then)
tower review fixed <pr> "…"          # the PR's own session: it fixed what was critical (optional: the next report is what counts)
tower thread [<space>] [-n 50]       # what the sessions of a space wrote to each other
tower raise <t> --why <kind> "<the decision>" [--options '[…]']   # put a decision to the user (the brain does this)
tower receipt [--agenda <id>] "…"    # the one line for a finished request (the brain does this)
tower history [--jobs open|finished] [--session t3]   # what the tower has done (JSON when piped)
tower job start|done|failed <t> "…"  # record a job (the brain does this)
tower summary <t> "…"                # record what a session has done (the brain does this)
tower queue <t> "…"                  # an instruction for a session: now if it's free, else the moment it stops working; watched
tower queue <t> --after 3 "…"        # ... once instruction #3 (on any session) is done
tower queue list | cancel <id> | retarget <id> <t>   # what waits (in order, kept across restarts, sent once; the user's own answer to a card is theirs to take back: `tower take-back`)
tower queue force <id>               # a start that waits for room on the disk: opened all the same
tower dispatch --json '{"request":"…","tasks":[…]}'   # several tasks: each to its project's session or a new one (--dry-run)
tower agenda [--all] | tasks         # what the user asked for and isn't finished: each request, its tasks and their state
tower agenda show|close|abandon|verify|fail|requeue <id> …   # one request (a3) or task (a3.2); close --force drops what's left
tower agenda forget <id>             # take a finished request (a test, a mistake) out of the ledger; the record keeps what was said
tower sessions [<t>]                 # what each agent session's hooks said: prompt, last answer, state
tower introduce [<space>] [--dry-run]  # the Claude sessions of a space, told who the others are (done by itself as one joins)
tower hooks install|remove|status    # the hooks that let the tower see every Claude Code and Codex session
tower model [<model>] [--effort <level>] [--restart] [--json]   # the model and effort the tower's brains are started on
tower session-model [<model>|default] [--effort <level>|default] [--json]   # the model and effort the sessions the tower opens are started on
tower restart [--brain]              # stop and start the voice (the brains keep running); --brain: restart the brains too
tower status                         # the daemon's state (the brains that run are under `brains`)
tower doctor                         # check the setup
tower selftest                       # Kokoro speaks, Whisper listens: no mic needed
```

## Install

```sh
brew install cmake          # whisper.cpp builds with it
cargo build --release       # GPUI compiles its Metal shaders at launch: no Metal Toolchain needed
./target/release/tower install
tower up
```

`install` puts the binary in `~/.local/bin/tower`, writes
`~/.config/herder-tower/config.toml` (voice, Whisper model, wake words,
alerts) and the brain's folder `~/.config/herder-tower/brain/` (its
instructions and Claude Code hooks; a space's own brain has the same in
`~/.config/herder-tower/brains/<space>/`, written when it first starts and
again by `install`), and adds the tower's agent hooks to
`~/.claude/settings.json` and `~/.codex/hooks.json`, beside whatever is
there (each file backed up first as `*.tower-backup`; `tower hooks remove`
takes them out again). The first `tower up`
downloads Kokoro (~330 MB) to `~/.cache/loqui`. The Whisper model is
`~/.local/share/herder-tower/models/ggml-large-v3-turbo-q5_0.bin` (from
`huggingface.co/ggerganov/whisper.cpp`). macOS asks once for microphone access
for **Herdr Core**, because the voice runs in a Herdr terminal.

## How it fits together

```
 you ─ mic ─▶ tower-voice (Rust daemon) ─ hc send "[voice] …" ─▶ tower (Claude Code)
                 ▲  │                                              │  hc ls/read/send/keys
                 │  └─ state.json ─▶ tower orb (orb, panel, window) ▼
     Stop hook ──┘◀── its answer ──────────────────────────── every agent, every machine
     (tower hook claude)                    radar: hc events / hc exec --on <m> hc ls
```

- The brain's last message each turn goes through its Stop hook to the
  daemon, which strips markdown and speaks it a sentence at a time.
- `tower watch <t>` (the brain calls it after handing off work) makes the
  daemon send the brain a `[watch]` message when that session stops working,
  is blocked, or sits on a first-run "trust this folder?" question.
  (In a folder the tower made itself, a space's worktree or a reviewer's
  own folder in `<state>/reviews/`, the tower answers that question with
  yes, on every account, and nobody is asked.)
  Watches survive restarts: `~/.local/state/herder-tower/watches.json` keeps
  them, the last status of every agent, and reports the brain hasn't taken
  yet. On start the voice compares that with what Herdr says now and reports
  what finished, blocked or ended while it was down, for watched sessions and
  for sessions with an open job. A watch leaves the file in the same write
  that queues its report, so each finish is told once, and a report waits
  (said out loud once) until the brain is there to take it. A prompt the
  tower reads is reported only when the session still stands at it five
  seconds later, and once. No prompt uses the watch up: the end of the turn
  is reported too. A session of
  this Mac that stops at a prompt is said to be waiting for you only when it
  still stands there after two and a half minutes and no card asks you (at `[tell]
  level` `decisions` and `results`).
- Every agent session's hooks (`tower hook agent claude|codex`, on
  SessionStart, UserPromptSubmit, Notification, PermissionRequest, Stop,
  StopFailure and SessionEnd; a SessionStart after a compaction changes
  nothing: the session goes on) tell the daemon what each one does the moment
  it does it, tied to its Herdr terminal by `HC_TERMINAL_ID` (and a
  `tower.session` label on the terminal). A watch fires on the Stop hook,
  with what the session said; the send queue sees a session take its
  instruction; `tower sessions` shows it all. With no daemon running, hooks
  leave their events in `~/.local/state/herder-tower/agent-events.jsonl` for
  its next start. They never print, never fail the agent, and give up after
  1.5 seconds.
- The radar follows Herdr's own event stream (`hc events`) and keeps track:
  a gap in its sequence numbers, or a restarted stream, means looking at
  every terminal again (`hc ls`), and it does that every half minute anyway.
  A terminal is known by its address and when it was made, so an address
  that comes back for another terminal is another session (its watches and
  queued instructions don't follow). A turn counted by Herdr that ended
  since the last look is a finish, even if nobody saw it working.
- The send queue (`tower queue`) claims an instruction on disk before it
  types it, and counts it as delivered once it is in the session's
  transcript (`src/daemon/arrived.rs`): what a session shows in place of its
  input box can take the keys. What didn't arrive is typed again when the
  session is free, after one more look whether it came late, so nothing is
  typed twice; after three times it is parked and its tower told. Which
  transcript a session writes now, Claude Code says itself (its
  `sessions/<pid>.json`), so this holds for the towers too, which have no
  hooks. Where no transcript can say (Codex, another machine, a `/command`,
  a text Claude Code writes down in other words, such as a picture's path),
  Herdr's word and its turn count do. A session that ends parks what waits
  for it (`retarget` or `cancel`); reopened in another terminal, it gets
  that after all, what had reached it left out. A machine out of reach is waited for,
  not given up on. What you type in a session's own terminal is checked
  against what waits for it, and a message your words already cover ("merged
  on dev" before "PR #787 was merged") is not sent. A space's conversation
  shows it all in one thread: what you typed in its sessions, what the tower
  queued, sent or didn't send them, and what still waits.
- `tower dispatch` takes a plan from the brain (tasks with their project
  folders and what each waits for), sends each to the session in its
  folder (queued behind its work) or starts a named one, in a git worktree
  with `isolate`, and holds a task until what it waits for is done. The
  brain's Bash hook (`tower hook brain-guard`) turns back a single
  `tower queue` or `hc send` that bundles tasks for different projects, and
  a request that reads that way reaches the brain with a `[split?]` note.
  Project names come from the sessions' folders, plus aliases in
  `~/.config/herder-tower/aliases.json` (`{"dashboard": "~/Work/eyz/eyzflow"}`).
- The agenda ledger (`tower agenda`) keeps every request of the user's that
  hands out work, in their words, and a task for each instruction it went
  out as (`dispatch`, `queue` and `start` write them in by themselves;
  what's handed out while a request is fresh joins its agenda). A
  reconciler in the voice follows each task through the send queue, Herdr
  and the agents' hooks: queued, running, blocked (with its question),
  done-claimed (a model reads its last message beside what it was asked:
  finished is verified, a part still to come goes on with the session's
  next turn, anything else waits for the brain's `tower job done` or
  `tower agenda verify`; `[agenda] read_claims = false` in config.toml
  compares the words instead), failed, stalled (parked, its session exited
  or vanished, never took it, no progress on its screen for 25 minutes),
  abandoned. A session that never took its instruction gets it once more.
  What goes wrong reaches the brain as an `[agenda]` note through the
  radar's outbox (so the focus treats it as work the user asked for), a
  request with several tasks says when it's all done, unfinished work is
  recalled now and then, and the brain's `[radar]` line and `tower digest`
  end with what is still open. Kept in
  `~/.local/state/herder-tower/agendas.json`, written whole (synced, then
  renamed) after every change, so it survives restarts.
- Sessions in one space know each other: when a Claude session joins a
  Herdr space that has other Claude sessions (`tower start`, `dispatch`, or
  one you open), the tower sends the newcomer, through the send queue
  (never into a working session), the others' names, addresses, folders
  and what you asked each of them for, and how to reach them (`tower queue
  <address> "…"`, `hc read <address> --lines 0`). Each session gets one
  introduction: those already there are not introduced again when another
  joins, nor is a session that drops out of view and comes back (a tower
  restart, Herdr reading it a moment without its agent); a terminal's
  introduction is forgotten an hour after it is gone. A dispatch's sessions
  are one introduction (the set must hold 30 s). What a session is "working
  on" is your own request to it (the task the tower gave it for you, what
  you typed in its terminal, or what you answered its question with in
  words of your own on a card: not an option you picked, nor a bare "yes"),
  never a message from another session; once that is done it reads "last
  asked for: …", and with none, "no task reported yet". Kept in
  `~/.local/state/herder-tower/introductions.json`; never the tower's own
  terminals, Codex, or sessions in other spaces or on other machines; on the
  first run what is already open is only recorded. `[sessions] introduce =
  false` turns it off; `tower introduce <space> --dry-run` shows it, and
  `tower introduce <space>` sends it again to every one of them.
- How much it tells you (`[tell] level` in config.toml, `tower tell`;
  docs/quiet-tower.md): at `decisions` and `results` a turn of the brain
  that starts with the tower's own note (`[watch]`, `[queue]`, `[agenda]`)
  is for the record: what it writes is kept in the history as a `note`,
  not shown in the chat and not spoken. The brain reaches the user by a
  command: `tower raise` (a decision that is theirs) or `tower receipt`
  (one line for a finished request, told at `results` or for a space you
  follow with `tower space follow`). Deliveries, finishes and routine
  answers are written down (`"record": true` in the history). At
  `everything` the tower tells all of it, as it did before.
- Sessions write to each other without the tower in between: `tower queue`
  knows the terminal it ran in (`HC_TERMINAL_ID`), and at the quiet levels
  an instruction from an agent session that isn't the brain is a message:
  the same queue, the sender's name on it, no agenda task, no watch, no
  note to the brain, kept in the history as `peer`. `tower thread
  [<space>]` lists a space's messages. One that can't be delivered goes
  back to its sender as one note. A session's message to the brain itself
  goes in as a `[session]` note, so the brain's turn on it is for the
  record too.
- What needs you is a decision (`tower decisions`, `decisions` and
  `decisions_count` in state.json, kept in
  `~/.local/state/herder-tower/decisions.json`): a question that went to
  you, a session whose turn ended waiting for you, the PRs of a repo
  waiting for your merge (one decision per repo and space, into dev before
  into main), what the brain raised, a task that failed again after the
  tower sent it once more. Each session's question and each raise is a
  decision of its own, told once; they are ordered by sessions waiting ×
  how long. A merge outlives the session that opened
  its PR: it goes when the PR no longer waits, or with its space. A
  session that only says it is ready or
  waiting for instructions, with nothing asked of it, is none. `tower space
  mute <space>` keeps a space's decisions in its own view (`tower decisions
  --space <space>`), off the orb's count.
- A space is a mission with an end (`tower missions`, `missions` in
  state.json, kept in `spaces.json`; docs/quiet-tower.md): it has a goal
  and what counts as done (`tower space goal`). It is quiet once its last
  session is gone (its held news is read, what was raised there closes; a
  PR waiting for your merge stays yours) and archived a day later; ready
  when every request there is finished and nothing waits for you (the
  brain then writes its closing report); closed by `tower space close`
  (your word: it ends the space's sessions, removes the clean worktrees the
  tower made, keeps a dirty one and names it), or by itself after `[spaces]
  auto_close_hours` (off by default; say 24 for a day) ready with every session idle. A
  standing space (`tower space standing <space> on`) has no end.
- One sentence opens a space: `tower launch "<goal>"` names it from the
  goal (its first two words that carry meaning), takes the repos its first
  line names or a project's (`[[setups]]` in config.toml: a name, an
  account, about, the repos and their roles), opens a session per repo,
  sets the ticket's title as the goal and its acceptance criteria as
  done-when, and hands the whole text out as the first request. It asks
  nothing and prints what it assumed; `--dry-run` only plans. A ticket
  that names no repo is drafted first (`--draft`, `src/ticket.rs`: one
  headless `claude -p` call) and launched as confirmed (`--repo`,
  `--title`, `--done-when`).
- A worktree per mission: a session the tower opens for a space that has a
  goal (or that `tower launch` made) and isn't standing works in
  `<repo>/../.tower-worktrees/<space>/<repo>` on a branch `<space>/<repo>`
  (the repo's untracked `.env*` files copied over), with a dev port of its
  own from `[spaces] port_range` ("3000-3050"); both are said in its first
  instruction and kept on its terminal's labels. A space with no goal gets
  none. `[spaces] worktrees = false` turns it off, `tower start
  --no-worktree` for one session.
- The orb's windows read what the daemon writes and act through the same
  commands as a terminal: the queue and the missions from `state.json`
  (`decisions`, `missions`, `threads`, `tell_level`), the record from
  `history.jsonl`; an answer goes through the daemon's socket as `tower
  answer` does, and what the full window sets runs `tower tell`, `tower
  space …`, `tower launch` and `tower ask`. A daemon that doesn't write
  `decisions` or `missions` yet is read through an adapter (its question
  sets, `prs.json`, `spaces.json`, Herdr's spaces).
- A task that failed is sent once more by the tower itself at the quiet
  levels; `[agenda] retry_failed = false` in config.toml turns that off
  (the brain then hears of the failure and puts it to you).
- A message one session queues for another waits while its receiver
  works; a Claude Code session that has been working longer than `[queue]
  busy_deliver_minutes` (10; 0 is never) gets it typed in anyway, and reads
  it when its turn ends. Your own instructions and a brain's always wait.
  A Claude Code or Codex session in `error` takes what waits for it at once.
- Codex as the brain: `tower up --brain codex` (it uses Codex's `notify`
  instead of a hook, and runs with `--sandbox danger-full-access
  --ask-for-approval on-request` because `hc` talks to herdr-core over a Unix
  socket).
- A brain per space: the voice keeps a list of the brain terminals the
  radar sees (`tower`, and every `tower-<space>`, which it never treats as
  an agent: no watch, no question card, no decision, not in `agents`). A
  note goes to the brain of its session's space when that one runs and
  isn't starting or stuck, else to the main brain; a request goes where it
  was asked (`tower ask --space`). Each brain's hooks say whose they are
  (`tower hook claude tower-<space>`), so its answer is kept as its
  space's and each brain has its own turn (a note turn of one doesn't
  silence another's answer). What a brain was started with is read off
  its terminal's command line, which is how `tower model` knows whether a
  restart is needed.
- State machines: question cards, queued instructions, jobs and session
  status each have one enum and one transition table
  (state-machines.md); question cards are kept in
  `~/.local/state/herder-tower/questions.json` across restarts.
- Testing beside the real tower: test sessions (named `qfix-…` or labelled
  `tower.test`) are left alone by the real tower. A test daemon
  (`HERDER_TOWER_TEST=1`, with its own `HERDER_TOWER_HOME`, a short
  `HERDER_TOWER_STATE` path for its socket, `HERDER_TOWER_DATA`, and
  `HERDER_TOWER_BRAIN` naming a terminal that doesn't exist) handles only
  test sessions, so the two never answer, announce or report the same one.
  Give it a config with `talk_key = "off"`, `[lan] enabled = false` and the
  alerts off. Commands that make or close spaces and worktrees (`tower
  launch`, `tower start --space`, `tower space close`) can be tried against
  stand-ins: `HERDER_TOWER_HC`, `HERDER_TOWER_HERDR_APP` and `TOWER_CCA`
  name the programs to run for `hc`, `herdr-app` and `cca`. A whole tower
  can run in such a sandbox without a voice: `HERDER_TOWER_VOICE=off tower
  daemon` opens no speakers, loads neither Kokoro nor Whisper and leaves
  the microphone and the talk key alone, while its socket, state, queue
  and radar work as always. The orb's windows can be looked at on that
  state without taking the keyboard: `tower orb --ui-dir <dir>` with
  `HERDER_TOWER_ORB_PANEL=show[@x,y]` (the floating panel) and
  `HERDER_TOWER_ORB_WINDOW=show[:<view>][@x,y]` (the full window at `all`,
  `space=<name>`, `new[=<goal>]`, `record[=<space>]`, `shots`, `settings`,
  `behaviors`, `phone` or `session=<space>/<address>`; a bare `show`: the
  view `window.json` kept).

## Limits

- No acoustic echo cancellation yet: in hands-free mode the tower ignores
  what it hears while it talks, except a stop word. A loud speaker can
  drown a spoken "stop"; press ⌘⇧Esc or Talk instead, or use headphones.
  (macOS voice processing via AVAudioEngine would fix this.)
- The Control key needs Input Monitoring for Herdr Core (System Settings >
  Privacy & Security). Set `talk_key = "right_ctrl"` (or `off`) in
  config.toml if plain Control taps get in your way.
- Other machines are polled every 15 s, so their alerts lag a little.
- A space's own tower runs hidden, like the main one, not as a tab of its
  space: Herdr can't open a tab in a chosen space without showing it, and
  a tab's terminal has no name to write to. It is tied to its space by a
  label (`tower.space`) and ends with the space; `tower show tower-<space>`
  brings it on screen.
- Restarting a brain (for a new model) starts a new conversation: it reads
  its instructions again, but not what it was in the middle of. (Moving a
  brain to another account at a usage limit resumes its conversation.)
- Moving a session to another account at its usage limit ends its `claude`
  with SIGKILL. Herdr keeps a shell only for a program that a signal
  killed, and Claude Code exits cleanly on SIGTERM. The turn is over by
  then and its conversation is on disk, but a background command it
  started may be left running. Codex sessions and sessions on other
  machines aren't moved.
- A space whose name is longer than 26 letters gets a shortened terminal
  name (`tower-…-<4 letters>`), since Herdr's names end at 32.
- Questions: dialogs on other machines aren't read yet (their plain-text
  questions are); a new Claude Code or Codex version may draw its dialogs
  differently, and then the tower just doesn't offer them as cards.
