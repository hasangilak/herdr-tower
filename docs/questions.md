# Questions: what sessions ask, answered for you or with a tap

Sessions ask in two ways, and both become the same **question set**:

- **A dialog** (`kind` `claude-ask`, `claude-plan`, `claude-permission`,
  `codex-menu`): the session is blocked on a terminal menu.
- **Plain text** (`kind` `text`): the session finished its turn with a
  message that asks the user something ("Want me to open the PR, or wait?").

The tower's brain recommends three answers per question and decides, by the
**90/10 rule**: it answers routine ones itself (about 90%) and leaves the
rest to the user (see "Who decides").

When a Claude Code or Codex session stops to ask something in a dialog, it shows a
terminal dialog: Claude Code's tabbed questions (`AskUserQuestion`, one tab
per question, options, "Type something", a review tab and Submit), its
plan approval, its permission prompts, Codex's approval menu. The tower
reads that dialog into a **question set**, shows it in the Mac panel and the
Android app, gets three recommended answers per tab from its brain, and
types the user's answers into the dialog for them, step by step, checking
the screen after every step.

Code: `src/questions.rs` (reading, the data, answering), `src/daemon/asks.rs`
(the open sets, the brain, notices). Fixtures: `tests/fixtures/questions/`
(real screens and a transcript, captured from live sessions).

## Reading

The radar sees a session turn `blocked` (herdr-core's status, with `kind`
`question` or `permission` and a one-line `msg`). It reads the session's
screen (`hc read`) and finds the dialog at the bottom:

| Dialog | Recognised by | Kind |
|---|---|---|
| Claude Code questions | the tab bar `←  ☐ Database  ☒ Features  ✔ Submit  →` (one question: ` ☐ Color`) | `claude-ask` |
| … its review tab | `Review your answers` | `claude-ask`, `submit_state: review` |
| … since 2.1.355 | the tabs in one line under a rule, `Ask  Database ✔   Features   Submit` (one question: `Ask · Color`) | `claude-ask` |
| … its review tab | `Database:  Postgres` for each tab over `Submit answers` and `Cancel` | `claude-ask`, `submit_state: review` |
| Claude Code permission | `Do you want to …?` with options right under it: `Do you want to proceed?` (a command), `Do you want to make this edit to x.md?`, `Do you want to create x.md?` (a file) | `claude-permission`, with `target` (Herdr's line in full: `Update: /path`) |
| Claude Code plan | `Would you like to proceed?` under the plan | `claude-plan` |
| Codex approval | `Would you like to run the following command?` | `codex-menu` |

Options are the numbered lines (`❯ 1. Postgres`), their descriptions the
indented lines under them; multi-choice options have `[ ]` / `[✔]`. For
Claude's questions the screen shows only the current tab, so the tower also
reads the session's **transcript** (`~/.claude/sessions/<pid>.json` names it;
the account's config folder for other accounts): the last `AskUserQuestion`
call without an answer has every question, option and the multi-choice flag
exactly (`exact: true`). Without it, the other tabs are known only by title
until visited. A call is open until its answer is there, or until its session
went on without one (its next message, its next prompt).

**That it is a question** is known before a word of the screen is read
(`claudes_dialog`): from that open call, and from Herdr's `kind: question`
(its hook heard Claude Code ask for `AskUserQuestion`). The screen only says
where the dialog stands, and that it is still that one (`asked_on`): the
question and options it shows must be those of one tab, the titles over them
those of the call. So a question never becomes a permission, however its dialog
looks:

| Open call | On the screen | The set |
|---|---|---|
| yes | the call's dialog, in a look the tower knows | all tabs, answered from here |
| yes | anything else | all tabs with `cut`, the user's, `why`: it can only be answered in the session. Nothing is typed |
| yes | a permission's or plan's prompt with other words than its questions, and Herdr doesn't say `question` | that prompt |
| yes, and a command of its message waits too | a prompt in any look, and Herdr says `permission` | that prompt: the command comes first |
| yes | a side question's panel | none, as for any prompt behind one |
| no, and Herdr says `question` | a dialog of Claude's questions | what shows of it, until the transcript has the call |
| no, and Herdr says `question` | anything else | none: looked at again, and the `blocked` card says what it asks |

A dialog that just came up is looked at up to ten times (about eight seconds)
before it counts as one that can only be answered in the session, so a slow
screen doesn't take a question from the brain. One that could be matched once
stays as it was when a later look misses it, and an answer looks again before
it gives up. On the Mac a card of that kind shows every question with its
options as text and one button, "Open the session"; as soon as the screen can
be matched, it is a card like any other.

The look since 2.1.355 (`src/questions/dialog.rs`) wraps its tabs and its
footer in a narrow window. In a low one it hides options (`↓ 2.`, `+2 more
options`) and, over a long question, its start with the tabs (`↑ 3 more
lines`): the question is found by its end and its options then, and which other
tabs are answered stays as it was known. A choice made before has a `✔` behind
it. Fixtures: `claude-dialog-*`, from sealed runs of Claude Code 2.1.358 with
made-up questions.

A dialog it doesn't know by its question is a question set too, when the
screen ends on a menu: numbered options, one under the cursor, and `Esc to
cancel` under them; its question is the line over them that asks (`…?`).
It is a `claude-permission` (answered by its option's number), for the brain
and, when put to the user, with its options on the Mac and the phone. Only a
screen with no such menu gives no question set (the `blocked` card).

A side panel open beside the chat is no part of a dialog. Its border stands
in one column over many rows (from the top of the screen, or beside the
answer under the cursor), and every row is read up to it (`own_side`). A
table inside a command begins under the dialog's header and ends before its
answers, so it stays whole.

**Only a part of a prompt.** A prompt can be taller than its terminal: its
start has scrolled away. Its whole command then comes from the session's
transcript. When that doesn't have it, or something the tower doesn't know
stands beside the dialog, the set has `cut: true`, and it is the user's at
once: its `reason` says that only a part of it can be read and that they
should look at the session first, its title is "Allow this? Only a part of it
can be read here", no answer is recommended, and the tower never answers it,
whatever its other rules say (`questions::unread`). A file prompt is judged
by the files its question names, so a long diff doesn't matter.

Every change of herdr-core's status line (a new tab, a new question) reads
the screen again, and so does the user answering the dialog in the terminal
tab by tab (which changes nothing in herdr-core's status): while a dialog of
several questions is open, its screen is looked at again about every 1.5
seconds, and read again whole when it shows another tab or other tabs
answered (`Asks::follow`, `questions::dialog_moved`). `current_tab` and each
tab's `answered` (and `answer`: the review tab lists the answers given, a
multi-choice tab shows its ticks) follow the dialog, and so do the cards on
the Mac and the phone, and the decision's title; the set's `id` (a hash of the session, kind, title, detail
and questions: another command or plan is another set) stays the same while
the questions do, so recommendations stay with it. When the session stops
being blocked, its set closes, and the same dialog asked again later (the
next "Allow Bash: npm test?") is a new question: told to the brain again,
with its own 40-second timer. A dialog the user dismissed stays away while
the session still shows it.

What a turn ended on is different: when nobody answered it (its session only
went on, after a note or a job that ended) and the same session ends a turn
on the same question again within an hour, it is the same card again. It
keeps its id, says "Asked again: its session went on without an answer", shows
the new message, and isn't told or notified a second time
(`AGAIN_UNANSWERED_MS`). One the user answered is a new question. The same
question is the same word for word, case and the punctuation around the words
aside (`questions::what_it_asks`): the whole message, commands as they are
written. A report in front of it counts too: "Shall I merge #12 anyway?" is
another question once the report says that the order tests fail. Once the brain
has read the question, its wording counts as well (`turn_asks`): that is what
the card says. In doubt it is told: a question told twice costs a look, one
kept silent is a yes to something the user never saw. The same holds while the
card is still up.

A turn the user stopped with Esc asks nothing: Claude Code's own line under
it ("Interrupted · What should Claude do instead?") makes no card.

**A prompt that takes itself back.** When Claude Code can't rule out a
dangerous removal it asks, and with nobody to answer it counts down ("will
automatically block this request in 1:56"), refuses the command and goes on.
Such a prompt becomes no card and is told to nobody while it counts down: its
`decision` stays null, whatever is recommended (`src/daemon/asks/withdrawn.rs`,
`questions::passes`). Only when the countdown is on its screen, the whole
command is known, and the possible removal is all that speaks against a yes:
Claude Code's own warning, or removals that stay inside the session's own
temporary files (its scratchpad, a `mktemp -d` of the same command, what an
earlier call of it made). A command that by its own words deletes anything
else, deploys, pushes to a shared branch, or touches money or secrets is the
user's at once, as ever; with the policy `ask-everything` every prompt is.
Nobody says yes to it for the user. What becomes of it:

- Refused by itself (the session's transcript says so): one line in the
  record, "… -> Claude Code refused it by itself, as nobody answered in time",
  and a note to its space's tower, which can tell the session a way that
  deletes nothing. Kept in `questions.json` (`withdrawn`).
- The same removal again, or any other of that session within ten minutes:
  the user's at once, and the card says what was refused.
- The session's turn ends on the refusal: a card that says what was refused.
  What it asks or waits for then has its own card, which says it too. When
  only its own temporary files would have been deleted, they may stay: no
  card, but its space's tower gets a `[watch]` note, tells it to go on, and
  says so when it can't.
- Still on the screen 20 seconds after its time: the user's. So it is at once
  when its countdown is gone and it still stands there: any key at the prompt
  ends the countdown for good, and nothing takes the prompt back after that.
  (One taller than its terminal is read again then, `questions::redrawn`: the
  user's after the usual wait.) Its card says "Its countdown is over, and it
  still waits for an answer."

The countdown is no part of what the prompt asks: ticking, gone, or only just
begun, and on however many lines a narrow terminal draws it, it is the same
prompt with the same id (`questions::steady`). One too tall for its terminal
shows a few more lines of its start in the countdown's place: the same prompt
read again (`questions::redrawn`), so its card goes on. An answer from a card ends it
too, with the key that goes before every answer, and goes in all the same. Where
more lines show after that key, the prompt is looked at once more: its command
has to say that it is still the one the answer is for (`Asks::is_still`). Where
the command isn't known, nothing is typed. The card has the new lines and says
so, and the next press goes in.

An answer is for the command it was given for (`questions::same_command`).
Two commands can end the same, and all that shows of both in a low terminal is
that end: where the tower knows both from the transcript and they differ, the
second is another prompt, with an id and a card of its own
(`Inner::own_id`), and neither the user's yes to the first nor a late one of
the tower's goes into it, also when the tower started anew in between
(`past_ends` in `questions.json`). Where neither is known, the lines on the screen have
to be the same but for the countdown. Where only the first is known, the next
prompt may stand there before its transcript has it: it is looked for a second
longer, and then the prompt goes on by its lines alone, without what was said
about the command. Else nothing is typed, the card shows what is asked now, and
the answer is given again. Keys that had to wait for the terminal look at the
prompt once more before they go in.

## The question set

```json
{
  "id": "q2bd2c2bc9b6a", "session": "t22", "name": "Claude in eyzflow",
  "kind": "claude-ask",            // claude-ask | claude-plan | claude-permission | codex-menu
  "title": "3 questions: Database, Features, Deploy",
  "detail": "",                    // the command, the plan
  "context": "Set up the new app", // what the session was asked to do (its open job)
  "tabs": [
    {"title": "Database", "question": "Which database should the app use?",
     "options": [{"label": "Postgres", "description": "…", "key": "1"}, …],
     "multi": false, "allows_other": true,
     "answered": false,             // ticked in the dialog's tab bar (answered there)
     "answer": "SQLite"},           // what it was answered with, when the screen shows it (left out otherwise)
    …
  ],
  "current_tab": 0,                // tabs.len(): the review tab
  "submit_state": "answering",     // answering | review | single (no submit step)
  "recommendations": null,         // null while the brain thinks; then [{tab, options: [{label, why, choice}]}]
  "status": "open",                // open | answering | answered | failed
  "error": null,                   // why answering stopped
  "exact": true,
  "cut": true,                     // only a part of the prompt is on its screen; of a claude-ask: it is answered in the session only; left out otherwise
  "at_ms": 1794171202515
}
```

It is in the daemon's `state.json` (`questions`, and each agent's
`question` id), in the phone API, and pushed as a `question` event.

## Plain-text questions

When a session goes from `working` to `done` or `idle`, the tower reads its
last message (from its transcript for Claude Code on this Mac, else from its
screen without the interface around it) and checks the end cheaply: a `?`
near the end (not in code or a link), "want me to", "should I", "which do you
prefer", "let me know", "soll ich", … or options laid out to choose from.
Only then does it open a `text` question set (one tab, its guess at the
question, `allows_other: true`) and send the brain
`[question-text] <session> <id> <json>` (the message's end, what the session
was asked to do). The brain says what it really asks (one or more
questions, each with three replies) or `tower recommend <id> --none`, which
closes it. A text question set closes by itself when the session starts
working again (it got a prompt from anywhere), and can be dismissed
(`DELETE /v1/questions/{id}`, `tower dismiss <id>`).

A reply that still waits for its session's turn to end can be taken back
(`tower take-back <id>`, Undo on the Mac and the phone): it never goes in and
its card is open again, saying so. It goes in or it is taken back, never
both: both take it out of the same place, under one lock
(`Asks::take_back`, `Asks::due_reply`). A session takes back the tower's own
answers; the user's only with words they said to it since they answered
(`--user-said`, compared with what they told it: `asks::Word`). What counts is
the whole sentence those words stand in, and when it may not ask for that
("don't take it back", a "yes" to something else) a model reads it first
(`Asks::meant`). Then the card says who did it and with which sentence, and
they are told once. Words typed on a card that are still being read
(`daemon::askback`) are the user's answer here too: the same word is needed,
and they are told the same way. A terminal the
tower knows no session in is not taken for the user. The tower's own
taken back is undecided again, and the user's after the usual wait.

A reply that waited says what it answers when it goes in: `About "Want me to
open the PR, or wait?": Yes, open it.` The turn it waited for may have ended
with another question by then. (An answer that is a command, `/compact`, goes
in as it is; one that begins with a path, `/var/data`, is no command.)

Its answer is **one reply** typed into the session as the user would (no
sender note): the chosen recommendation's text or the user's own words
(typed or spoken, with files attached as the panel does), several questions
numbered `1.`, `2.`, …. If the session is working again by then, the reply
waits (`status: queued`) and goes in when that turn ends, however long the
turn takes, a restart of the tower included: it is kept as waiting until it is
noted as on its way in. A waiting reply is dropped when
the session is gone, when it finished and started a turn of its own meanwhile
(herdr-core's turn count; a dialog on the way doesn't count), or when that
turn ended over 30 minutes ago (the tower wasn't there to type it). The
user's answer then comes back to them, with the reason and their words; one
the tower gave itself goes back to the brain (`[queue] <session> didn't get
your own answer …`), and the user isn't told. It is typed only while the
session is idle or done (read again just before; `hc send --if idle` when
idle), never into a dialog.
What a session shows in place of its input box can take the reply. When Herdr
sees no turn start on it and the session's transcript doesn't have it, it is
typed once more; when the session takes neither, the card comes back
(`until_in`).

The turn Herdr saw may have been about something else, so the user's own
answer is looked for in the transcript as well (`src/daemon/asks/landed.rs`),
behind where that ended before the first key. Until it is there, nothing that hangs on it is done: its words are no request
in that session yet, and no card beside it closes. When it still isn't there
after 8 seconds:

- its card is open again and says "Your answer didn't reach the session: …",
  with that answer among its choices, and the user is told once. It isn't
  typed again by itself. For another minute it may still turn up; the card
  then closes with it. However long after that the user answers the card
  again, the first answer is looked for once more (below). It closes as well
  when the user gives the same answer in the session's own terminal;
- no card comes back when the whole answer stands at the end of a longer
  message: it went in behind something that stood in the input box already
  (half a line, a stray key), and counts as in. The record says so. (One
  word that only ends another one, or a number, isn't it: "1" in "#31". Right
  behind half a word it can't be told from that, so the user hears of it);
- none comes back either when its question is over for another reason: the
  user typed there themselves, the session asks something else by now, or it
  has ended. No card says so then, so the user has their words back in a note
  ("Your reply to … didn't go in: …"), once, and the record has a line. The
  words of another answer they gave meanwhile stand in it as well. The same
  holds for an answer that waited for the turn's end and couldn't be typed
  then. A line counts as typed by the user only when that is sure.
  With a doubt their card comes back: a line that still waits in the
  session's queue, one that waited there since before the answer, or one
  from before the tower last started. A session that is over is asked by the
  transcript it left, also when the tower starts again only then;
- nobody can tell for Codex, another machine, a `/command`, a text Claude
  Code writes down in other words, or a session that writes another
  transcript by now (`/clear`, a move to another account). The answer counts
  as in, and the record has a line that says so.

One look that fails (Herdr doesn't answer) decides nothing: the next one
does, and only when none of them worked can nobody tell. An answer that was
typed and that the session didn't take is a lost answer like any other.

One answer to a question goes in at a time. While the first is being typed
and looked for, also right after a restart, a second one isn't typed. The
same words count as answered; when the first then fails before anything was
typed, the card says so, as whoever sent the second reads no error. Other
words are refused as `changed` ("Not sent: your first answer is still on its
way into …") and are among the card's choices in the moment it is open again,
as soon as it is known what became of the first. After three minutes the
first one holds nothing up any more. (`changed` comes only while the first is
being typed, or after a restart. While it is looked for, the card is answered:
another answer is refused as `answered`, and its words aren't kept.)

A question the user's answer to went in is theirs, also while its card is open
again: the word of a tower that was asked first isn't typed over it and
doesn't close it, a restart leaves the card open while its session works, and
it is on hold no longer. (One whose answer they took back is as it was.)

The user answers a card that came back, and the first answer is there after
all. The same answer: nothing is typed, the card closes, and it is an answer
like any other. Another one: nothing is typed either. The card stays open,
says "Your first answer reached … after all: …" and has the new answer among
its choices; the answer itself is refused as `changed`, with a sentence that
begins with "Not sent". Two seconds after that, their next answer is typed: it
is their word, now that they know. That holds over a restart, and nothing but
their answer, a dismissal, or the question being over closes that card. When
nobody can tell whether the first is there, the second is typed.

A dialog is answered with keys, so the result of its call tells. One that
still stands there after 8 seconds without a result is open again; one that is
gone and has none yet (its command runs) is left alone. While Herdr says
nothing, neither is known: the next look decides, and after a minute without
one the card is open again and says just that. All of this is kept in
`questions.json` from before the first key, and looked at again after a
restart.

A tower that stopped in the middle leaves the answer to the next one, and that
asks the session's transcript, not what the session does by then. There: the
question is over. Not there: its card is open again, as above. Nobody can tell
(another machine, another program, Herdr silent): nobody saw how the typing
ended either, so its card is open and says "Your answer may have gone in
already … Look there before you answer again", with the words. Nothing is
typed again by itself.

An answer the tower gave itself is kept there too, for as long as its typing
takes, and isn't looked for while that tower runs: it is the tower's to notice.
Only when the tower stopped meanwhile does the next one look for it. There: the
question is over. Else it is the user's from then on, its card says what became
of "The tower's own answer", and no tower answers it any more. While one is
typed, the user's answer to the same question is refused ("answers are already
going in").

When the user replies in the session's own terminal instead (its
`UserPromptSubmit` hook brings the words, and the tower didn't type them),
the set closes as answered with those words, and a reply the tower held for
it is dropped, never typed (the record says "Not sent: you answered it in
the terminal"). A question at the end of a turn the user typed there goes
to them as it is: escalated at once (`reason`: "asked at the end of a turn
you typed in its terminal"), with no `[question-text]` note to the brain,
and not said. docs/quiet-tower.md, "Answered in the session's own
terminal", has the whole of it.

A question nobody has answered is open again after a restart of the tower: the
same card, with its own answers, and not said a second time. That its session
is at work by then says nothing, since the tower that knew on whose prompt has
ended; it stays open while that turn runs, and from the next turn on it goes as
always. It is over only when an answer had gone in or waits there, or when the
session is gone. (An answer typed in the session's own terminal while no tower
ran is one it doesn't know of: the card stays.)

## A question back

Words typed on a card that ask something ("is it tested?") don't settle it
(`src/asked_back.rs`, `src/daemon/askback.rs`). This holds for every card
that takes words, on the Mac and the phone. What `tower answer` types from a
terminal is an answer as ever.

1. Words that clearly ask nothing ("do it", "the second one, on Monday") are
   an answer at once (`may_ask`). A question needs no question mark and may
   stand behind a yes ("sure but is it backed up"), so any question's word, a
   condition or a "but" is enough to have the words read.
2. The others are read by the model, a few seconds: do they settle the card?
   "Yes, why not?" does, "can you make it red instead?" says what to do. "Yes,
   but is it tested?" doesn't. Meanwhile the card shows as one whose answer
   goes in; a merge card stays as it is. When unsure, or when it can't be
   read, they count as a question.
3. A question leaves the card open, with its answers and "Waiting for the
   answer to …". The tower of its space gets it at once as a `[card]` note,
   whoever raised the card: the session that asked may be busy for an hour. If
   no tower had it when the daemon stopped, it is asked at the next start.
   When none can be reached, that question's line says so and why; an answer
   that comes all the same stands there instead, and nobody is asked again.
4. `tower explain <card> --question <n> "<answer>"` puts the answer on the card
   with who gave it, and says it to the user, at every level of telling (not in
   a muted space). Every question on a card has its number, in the note and on
   the card; without it the command is refused as soon as there is more than one.

Whatever else the user does with the card while its words are read (an
answer, Undo, dismiss, other words) wins, and the reading is dropped: never
both. Put on hold meanwhile, an answer isn't carried out: the card says so, and it is
said aloud;
a question is still asked. Words that were being read when the tower stopped
count as a question. When the card is over by itself before they were read, the
user has them back in a note ([answer-endings.md](answer-endings.md) has every way
an answer can end, and who hears of it).
On a card with several questions the whole card stays open, and its other
answers are given again.

## A turn that a tower started

"Once you have settled this, I go on" at the end of a turn means whoever gave
the session that turn's work. When that was a tower (it queued the instruction,
or opened the session with it), the question or the wait goes to that tower
first, not to the user: a `[question-text]` note with `"yours": true` and the
end of the message whole, `reason` "put to the tower whose instruction it
works on". No card, no "waits for you", nothing said.

- **Whose turn it is:** each session keeps the tower it works for
  (`AgentSession::works_for`, in `sessions.json`). It is the tower whose
  instruction came last; from the moment the user speaks there (in its
  terminal, from the panel or the phone, or with their answer on a card) it is
  nobody, for that whole turn. Notes, messages between sessions and the
  session's own prompts change nothing.
- **It is over** when that tower's next instruction to the session answers it
  (a model reads both; when the tower stopped before that was read, the next
  one reads it again, from the queue's file, and nobody else is asked until
  then; when it can't be read, the card says "It may be answered already, a
  tower wrote there …"), when the tower answers it with `tower recommend
  --decision auto`, or when it says that nothing is open (`--none`).
- **It becomes the user's card** when the tower passes it on (`--decision
  escalate`, however sure that tower is of what it would pick: the scores don't
  turn this one into an answer), when what it would answer is the user's after
  all (`questions::kept`, also with `--decision auto`), when it says nothing for ten minutes (counted from when it was
  asked, also over a restart), or at once when that tower can't be reached.
  The card says which of these it was. One it didn't answer in time still
  closes when the tower answers after all, in either way (its note can have
  waited while it was busy). Its next instruction doesn't close one it passed
  on.
- **It takes the card back.** With `tower recommend <id> --none`, when it was
  late, or passed it on itself though no rule kept it for the user
  (`QuestionSet::passed_on`): that tower only, in its own terminal, and only
  while the user has done nothing with the card (typed on it, put it on hold).
  A card that was the user's from the start, or that a rule or the scores left
  to them, is no tower's to take back.
- **What stays the user's from the start** (`questions::the_users`): merging,
  releasing, production, deleting, money, secrets, access, what goes to other
  people, what stops or installs a program, also when that stands only in an
  option or in the sentence after the question; and everything with `tower
  policy ask-everything`. These are words. What they miss does reach the tower,
  whose list of what to pass on (questions-90-10) is the same as ever.

## Waiting for you

(For a turn the user started, or one nobody knows the giver of.)

A turn can also end handing something to the user without asking a
question: "PR #1250 is open; the merge command is blocked for me, so you need
to merge it. I'll wait." (`questions::waits_for_user`, checked before the
question test). In its last few sentences, one addressed to the user ("you",
"the user") that names something to do (merge, approve, review, test,
decide, log in, install …) and asks or waits for it ("please", "must",
"need to", "once you", "waiting for"), or a plain "waiting for your …",
"over to you", "bitte …". Links are left out of it.

What a sentence says is *not* asked counts for nothing: "Nothing is waiting
for you here", "you don't need to merge it", "it was waiting for your yes",
"it isn't waiting for you yet", a quoted "Waiting for you:". Only that part of
the sentence goes, so "Nothing has changed: #12 still needs your merge" asks
on.

Words alone don't always tell ("You don't need to merge #12, but #13 waits for
your yes"). Where only such a part speaks against a request
(`questions::may_wait`), the turn is never dropped: the brain reads it, as a
question at the end of a turn (`[question-text]`, with the sentence as
`may_wait`). It says `--none`, which is written in the record, or what is
asked, and that is the user's: never answered by the tower. From then on it is
a wait like any other: held while its PR's review runs, and no second card
beside the merge card when it asks for that merge and nothing else: every word
of it is one that "Should PR #12 be merged now?" is made of. With any other
word ("… or close it?", "… with the old prices?", a branch: "Merge dev into
main?" is a release), beside a second question, or with two PRs named, it is a
card of its own. With no word from the brain
in time it is the user's card as it is ("maybe, no recommendation came in
time").

A session's own words are held to the same (`decisions::merge_ask`): what is
to be merged is the PR itself, into its own base. "Please merge dev into
main", "once you merge main into it", "dev waits for your merge" and the same
in German are a card and an alert of their own, though the message names one
PR only; that PR's merge doesn't close a wait for a release. In doubt it is a
card of its own.

"… waits for your …" and "wartet auf dein …" are heard for such a merge and for
a release (`decisions::no_prs_merge`), not for a PR's: its merge card asks it.

A turn that ends on an open PR has that PR's merge card, and the card asks the
merge and nothing else. What the turn asks beside it is never dropped for it
(`beside_merges` in `src/daemon/asks.rs`), whether the PR has its card, is a
draft, is under review or is another session's:

- a question ("PR #12 is open. Should the old prices stay?") is read by the
  brain like any other at the end of a turn, also beside "it waits for your
  merge"; so is a sentence that may ask for something else;
- a wait that isn't wholly the merge of one of those PRs (`merge_ask`: "Once
  you've merged #12, may I throw the old labels away?", "Please merge dev into
  main") is read by the brain too, before the user gets a card, also when the
  merge is asked after it ("Please confirm the price list. Please merge #12.");
- so is a yes to something else after which the session merges by itself
  ("Waiting for your OK on the new prices, then I merge #12", "Wenn die Preise
  für dich passen, werde ich #12 mergen"): that is no merge ask, though it
  names the merge (`more_than_the_merge`).

Only a turn that asks that merge ("Please review and merge #12" as well: the
user looks at a PR on its merge card), or nothing, ends with the merge card
alone. In doubt it is a card more.

It needs the user as a blocked session does:

- a `text` question set whose question is that sentence, `decision:
  escalate` from the start and `reason` "it waits for you to do this": the
  brain is not sent `[question-text]` (it can't merge or test for them, and
  mustn't answer for them). The user replies from the card ("merged, go
  on") as to any text set;
- the session's open job goes to `blocked`, with the request as its text;
- it is said: "<name> waits for you: <request>", by the tower; from a space
  out of focus, as "In <space>: …". When the brain watches that session, the
  watch's report says it instead (`[watch] … It is waiting for the user to
  act: "…"`), marked blocked, and the job is blocked rather than done.
  (At the quiet levels of `tower tell` the tower says it itself either way,
  once per decision: see "Decisions" below.)

Idle is not blocked: a turn that ends saying only that the session is
ready ("I'm waiting for your instructions", "I have no task yet":
`questions::ready_only`), from a session nothing was asked of (no
instruction queued for it, no agenda task it is on, or one that itself told
it to wait for instructions), makes no card, no alert and no decision.

## Decisions

A set that is the user's (`decision: escalate`, a wait card too) is a
**decision** (`src/decisions.rs`, docs/quiet-tower.md step 3): one per
space and what is asked. Each session has its own, also when others end on the
very same message: its answer goes to who is on it, and nobody can tell from
the words whether two sessions mean the same ("I will reset my local database
right after it. PR #12 is green. Shall I merge it?"). Several sessions that
wait for the merge of one PR still meet: their waits go into its merge card.
Two open cards with the same last question carry the sentence before it in
their title. A card an older tower shared stays its first session's; the
others get their own and are told. The decision's options are
the recommendations (the first is the pick), and `tower answer <decision
id> --choice <n>` answers every set in it. It closes with its sets.

**A raise** (`tower raise`) is a card of its own too, whoever raises it. It is
an open one again only when it says the same to the letter about the same
session: line, detail, options and the words behind them. With anything else
in it, it gets another card, also when its session has one in like words, and
the open one stays as the user read it. A question its session asks itself
takes its place only in the very same words, when the raise has no more to
read: one card, told once. Otherwise both are cards, both are told, and an
answer to the question that settles the raise too (a model reads that) closes
it. One
about a session that has ended never joins a living session's card. A card has several sessions only
when the tower opens it for all of them at once (a review its reviewer and its
session don't agree on), or when towers raise one cause of the whole account
(billing, an expired token, an outage). There every session hears the same: the
button you pressed, by its label, that this is no yes to anything the card
doesn't name, and to start again what the cause had stopped. The words behind
a button (`"text"`) are one session's, and you didn't read them, so they
aren't sent. A merge raise goes into its PR's merge
card: the PR is the same in any words.

**No answer counts twice.** What is raised again after its answer is always a
new card, told like any other. Within half an hour it says "Asked again, 3
minutes after you answered: Yes". A merge whose PR has merged needs no answer:
the raise ends with its PR.

## Recommendations

When a new set appears, the daemon sends the tower's brain one line:
`[question] <session> <id> <json>` (the tabs with option indexes, and what
the session was asked to do). The brain answers only with

```sh
tower recommend <id> --json '[{"tab":0,"options":[{"label":"SQLite","why":"one file, enough for now","choice":1}, …]}, …]'
```

three per tab, each a valid choice (checked: an option index, `{"options":[…]}`
for multi, or `{"other":"text"}`). The set shows at once with
`recommendations: null`; they land with an `update` when ready.

The user reads the card, not the session's message. A question or label with
one of the session's own codes in it ("(d) and (c)", "S2-04", "f412":
`src/codes.rs`) goes back to the brain once, with why, and it writes it again
in words. That is checked when the card turns out to be the user's, whatever
the brain called it; what the tower answers itself isn't held up. When no
other words come in 30 seconds, the first ones stand (they are kept in memory
only: after a restart in between, the question comes without them).

**The first words stay on the card, word for word.** No rule tells whether
new words still say the same ("into dev" can become "into main"), so nothing
depends on one:

- A question with other words on top has its own right under them ("As asked:
  S2-04 as (b) or (d)?"), an answer its own under its new label ("First
  called: (b)"). That is decided by comparing the two, letter by letter.
- One that merges, deploys, deletes, spends or handles a secret (its words
  say so, or its card does: `src/stakes.rs`) keeps its own words on top. The
  new ones stand under them then, as the tower's ("In the tower's words: Delete
  the old price list (d) now?"), and so they do when a file, a branch, a
  ticket, a PR or an amount is gone from them.
- Read aloud, a question is said whole, also when it comes back from hold: the
  words on top, then the others its card has under them. Who only hears it can't look below, and their yes counts.
- An answer is taken by its first name too, for the answer it stood for: a
  window or the phone may keep the names a card came up with while it is open.
- Only words change (`codes::reword`): how the question is decided and scored,
  which answers there are, their order and what each one sends stay the first
  version's. New words find their answer by what it sends. When a question or
  an answer is missing, one sends something else now, or a question comes back in
  another one's place, the first version stands.

A session's own title with a code, or too long for a headline, gets one in
words (`crate::gist`) when its message says what the code is. The same goes
for it: its own words stand under it, whole, and one that merges, deploys or
deletes keeps them as the headline too, as much of them as fits there.

The brain's
turn for a `[question]` is never spoken and never kept in the chat (its
prompt rule says to stay quiet, and the voice drops what it writes then).

## Who decides: the 90/10 rule

With its recommendations the brain gives a decision: `tower recommend <id>
--decision auto|escalate --reason "…"`.

- **auto**: the tower answers right away with recommendation 1 for every
  question (it is always the default pick), once, and writes a history entry
  (`kind: answered`): "answered for you: Which test runner? -> Vitest,
  because …". It shows in the chat as a small event and is never spoken.
  On a menu (permission, plan, Codex) it only ever gives a plain one-time
  yes (`questions::safe_auto`): an option that would stop future prompts
  ("Yes, and use auto mode", "Yes, and always allow access to /tmp",
  "Yes, and don't ask again for …", "allow all edits during this session",
  bypass permissions, auto-accept edits) is swapped for the plain yes ("Yes",
  "Yes, proceed", "Yes, manually approve edits"); with no
  plain yes, or any other pick ("No", "Tell Claude what to change"), it
  escalates. This holds for every policy.
  Which yes and which no are plain is a list of what Claude Code and Codex
  really write (`PLAIN_YES`, `PLAIN_NO`); any other is none, so a new one
  costs a suggestion and never a permission.
  Its buttons say what they do (`questions::plainly`): one that picks
  anything but a plain yes or a plain no has the dialog's own words, whole,
  whatever the brain wrote for it, and is never the tower's pick. A yes that
  lasts makes way for the plain yes; where there is none, or for any other
  pick, nothing is suggested and the card has the dialog's own options. A
  plan's own no ("Tell Claude what to change") only waits for words: it says
  so, and what the brain would ask for is its reason. A
  question of Claude's that was read off the screen as a prompt (it has a
  line for an answer of one's own) keeps its suggestion.
- **escalate**: the card stays for the user, who hears one sentence: "The
  web session asks: Should I deploy to production? I'd say: Not yet." (held
  for later if another space is in focus, as notices are).

The brain's prompt has both lists (routine: naming, which of two reasonable
implementations, proceed, run the tests, edits and commands inside the
project, lint, local commits, the safe default, a dev deploy; for the user:
production deploys, pushes, merges to main or prod, deleting or overwriting, infrastructure,
secrets, money, outside the project, security, big scope or product
decisions, anything surprising or uncertain). The daemon enforces the hard
part whatever the brain says (`questions::must_escalate`, on the title, the
detail, which holds a prompt's command, the context and the options, words
matched whole so "prompt" isn't "prod" and `pushd` isn't a push): a question
about deploying or releasing (`npm publish`, `cargo publish`; not `cargo
build --release` or release notes), pushing (a bare "push?") or merging (a PR,
`gh pr merge`), deleting or overwriting (`rm`, removing files or data, `git
clean`, `git checkout -- .`, `git reset`, `git restore`, `docker rm`, `docker
system prune`, `DROP`, `DELETE FROM`), rewriting git history (`git rebase`),
running as root or changing permissions (`sudo`, `chmod -R`, `chown`), killing
processes (`kill -9`, `pkill`), skipping the checks (`--no-verify`),
infrastructure, secrets or money always escalates. Money is read in a module of
its own (`src/spend.rs`): buying, booking, ordering, renting, upgrading or
renewing a plan, subscribing, paying, an answer with a price, in English and
German, in the question, its options and the sentence before it. What has been
paid already ("the run cost 2 dollars, shall I commit?") and what a shop's
software is made of ("the buy button") doesn't count, nor what the session's
task says. No yes of the tower's own (a PR, a dev deploy, "Always do this")
covers such a question. Beside these words the brain reads each question
itself, and money is the user's there as well. Right before an answer is
typed for the user the dialog is read again, and the policy, this rule and
the menu check run on what it shows now; if one fails, it escalates instead.

- **A dev deploy, or the deploy label on a PR into dev, is the tower's yes**
  (`src/deploys.rs`): asked in a dialog, at the end of a turn, as a Bash prompt
  (`gh workflow run <file> --ref dev`, `gh pr edit <n> --add-label deploy`) or
  raised by a brain, the tower says yes itself, in its own words: dev only,
  merge nothing, stop if a migration would go out. It reads the question clause
  by clause and takes it only when the deploy (or label) is all it asks; after
  "and" or "then" it knows only a look at the result, and anything else is the user's. The
  label needs a PR the tower follows with dev as its base. Still the user's: a
  deploy that would carry a database migration (the PR's review score, and what
  was merged into dev since its last known deploy, or in the last day when none
  is known), production, an amount or a spending
  cap anywhere in it, anything else asked beside it, and one the user said to
  wait with. That last is kept (`deploys.json`): "not yet" on such a card, "don't
  deploy dev until …" typed in a session, or `tower deploys wait`; it ends with
  their next go ("wait for the nightly", after a day).
- **"Always do this?"** (`src/standing.rs`, `standing.json`): the user's own
  answers are also kept by what is asked, in any space, as the brain names it
  (`tower recommend --asks "create a ticket"`). Five in a row that mean the same
  (yes, no, or the same pick) and the tower asks once, on a card: "Always do
  this" adds a behavior, and while that behavior is there and on the tower
  answers that kind itself when the brain's first pick is that answer; "Keep
  asking me" isn't asked again. Never counted: permission prompts and several
  questions at once. Never offered, nor answered by such a rule: production,
  releases, merges, pushes, spending, secrets, deletions, accounts and other
  people (`standing::theirs`, `must_escalate` and high risk, read again each
  time). `tower scoring` lists them.
- **A shell command pushes or merges only by its git and gh commands**
  (`questions::shell_command`, `without_data`, `pushes_or_merges`): for a
  Claude Code "Bash command" prompt or a Codex menu, the push/merge part of
  the rule reads the command itself: a real `git push`, `git merge` (past
  git's options: `git -C <dir> push`, `git -c k=v merge`), `git subtree|lfs
  push`, `gh|glab pr|mr merge`, `gh repo sync`, a `gh api` call on a
  `/merge` path, also as words a script runs (`["git", "push"]` in a Python
  heredoc). Not what the command only writes (the body of a heredoc fed to
  `cat` or `tee`, a message read by `git commit -F -`, the words of `echo`
  and `printf`), not prose like "merged" or "pushed", and not what the
  session was asked (its task saying "Don't merge or push." made every
  prompt of that session a push). `git merge-base`, `git log --merges` and
  `git stash push` are none. A heredoc whose end isn't shown is read whole.
  Questions in words ("Want me to merge this into main?") are read as before.
- **A file in Claude's own folder gets the plain yes** (`questions::
  memory_yes`, `file_write_targets`, `claude_folder_file`): a file prompt
  (Edit, Update, Write: "Do you want to make this edit to x.md?") whose file,
  in full from Herdr's line, and every file it says it modifies through a
  symlink ("This will modify <path> … via a symlink") are in a Claude folder
  (`~/.claude/**`, `~/.claude-accounts/<name>/**`, any
  `…/claude-profiles/<id>/home/**`), and are the file its question names,
  is answered by the tower at once with its plain one-time yes (never "Yes,
  allow all edits"): no brain, no card. Not the files that decide what a
  session may do or that run code: `settings*.json`, `.claude.json`,
  `.credentials.json`, `hooks/`, `plugins/` (those go to the brain). It
  came from a memory edit through orca's profile that waited 20 minutes as
  a bare card. With `ask-everything` it is the user's like every other.
- **Claude's own memory and notes get the plain yes** (`questions::
  memory_yes`, `Asks::memory_rule`): a permission prompt whose every
  sensitive-file target ("Claude requested permissions to edit <path> which
  is a sensitive file", and where it "resolves through a symlink to") is a
  file of Claude's own memory or notes (`projects/<project>/memory/…` or a
  project's `*.md` under `~/.claude`, `~/.claude-accounts/<name>`, or a
  profile's `…/claude-profiles/<id>/home` such as orca's under Application
  Support), and whose command does nothing this rule names once what it
  writes is left out (the session's task no part of it), is answered by the
  tower at once with its plain one-time yes, never an option that stops
  asking; the brain isn't asked and no card is made. With `ask-everything`
  it is the user's like every other prompt. Any other target, a second
  target that isn't memory, a reason it doesn't know, or a command that also
  pushes, deletes or the like: as before.
- **A harmless shell command gets the plain yes** (`src/command.rs`,
  `Asks::read_command`, `Asks::command_yes`). Two keys, and both must turn:
  1. **A rule** reads the command's shell lines for sure (`src/shell.rs`: a
     parser of what zsh, bash and sh agree on; what it can't read is a no)
     and knows every program in it and what it does with its words. It
     follows `cd`, variables, loops, functions, `bash -c`, `xargs`, `find
     -exec`, and reads the project's own scripts it runs. It says no to
     anything that removes a file but for the session's own temporary ones
     (below), writes over one of the project's that is there already, moves
     files out of it or applies a patch, that
     pushes, merges, deploys or opens a PR, reaches another machine or a
     paid service, reads a secret or a `.env`, stops a program, installs,
     runs as root, names production, changes what runs by itself (hooks,
     CI, an agent's settings), or writes outside the project (its worktrees
     too), the temporary folders and Claude's own notes. An unknown program
     or option is a no as well.
  2. **A reader** (one headless call, 20 seconds at most) gets the command,
     the scripts it runs and what Claude Code wrote under it, and says what
     it does and which of those harms it may do, each by name. A harm it
     left out of its answer is no answer.

  **The session's own temporary files** are its to delete (`rm`, `rmdir`,
  `unlink`, and nothing else in the command the user's): what is in its
  scratchpad (as Claude Code recorded it in its transcript, never the
  folder itself), what the same command makes first and isn't there yet
  (`mktemp` too), and what an earlier call of the session made there, a
  call that ran (`calls::own`: its `Write`s and what its shell lines made,
  read on from its transcript and a helper agent's), born while that call
  ran: one that was there already, or was moved there, keeps its older
  birth. Each place a target may be must be one, where it is written and
  where it really is (a link that leads out, a `cd` that may have failed, a
  git work tree, a temporary folder's own root, a pattern with a slash
  after it: the user's), and so must all a recursive removal would take
  with it: born since (since the session began, in its scratchpad), no
  `.git` anywhere in it, at most 50,000 things to look through. A command
  that makes a git work tree, moves, links or unpacks things (`mv`, `ln`,
  `cp -R`, `tar`, `rsync`…) or runs code of another language deletes
  nothing of its own: what that puts there isn't on the disk yet to look at. The reader is told
  exactly which ones, and only those aren't "deletes". `find -delete`, a
  script that deletes, `$TMPDIR` and a folder an earlier `mktemp` made (its
  name is only known when it runs) are still the user's.

  Claude Code's warning that it can't rule out a removal ("Dangerous rm
  operation not ruled out") doesn't make such a command the user's by
  itself any more: both keys read the command for a removal, and the reader
  is told of the warning. With either key against it, it counts as before.

  Only a command whose whole text is known: the pending call in the
  session's transcript, or in a helper agent's (`src/calls.rs`), that is the
  one on screen. Never one Claude Code asks about because a permission rule,
  an organization or a guard wants it asked. Both are looked at again right
  before the yes is typed, with the scripts as they are on the disk then.
  Otherwise the brain is asked as before, and with `ask-everything` it is
  the user's like every other.
- **What the reader says is the card's words too.** A command is code, and
  its title was often a line of it. The card now says what it will do, in a
  headline and a sentence or two, and has the command behind "Show the
  command". It takes a few seconds; until then, and when it can't be made,
  the card shows the command as before. One known only in part (a Codex
  menu, a prompt whose transcript can't be read) is told from what is there
  (`crate::gist`).
- `cargo test replay_a_captured_prompt -- --ignored --nocapture` with
  `HERDER_TOWER_REPLAY=<a screen>` (and `HERDER_TOWER_REPLAY_CONTEXT=<what
  the session was asked>`) reads a captured screen through the question
  reader and this rule, and `…_through_the_tower` through the daemon's
  decision (nothing is typed).

The user's policy (`tower policy`, `PUT /v1/questions-policy`, kept in
config.toml as `question_policy`): `normal`; `keep-moving` (the brain answers
borderline ones too, never the hard list); `ask-everything` (nothing is
answered for the user).

If the brain gives no decision within 40 seconds (it's away or busy), a
dialog escalates by itself (one that takes itself back: 20 seconds after its
time, see above). A dialog the tower can't read gets the plain notice, as
before.

## Answering

`POST /v1/questions/{id}/answer` (phone), the panel through the daemon
(`Request::Answer`), or `tower answer <id> --json '[…]'`. All of them, and an
answer to the question's card, come in by one door (`askback::given`): it finds
the card, has words read first that may ask something back, and says what
becomes of what was typed there before (docs/answer-endings.md):

```json
{"answers": [
   {"tab": 0, "choice": 1},
   {"tab": 1, "choice": {"options": [0, 2], "other": "Exports, as CSV"}},
   {"tab": 2, "choice": {"other": "Railway, with a staging app\nand preview deploys"}, "attachments": ["/…/attachments/…/1-sketch.png"]}
 ],
 "submit": true}
```

`choice`: an option's index (0-based), `{"options": [...]}` (multi-choice),
`{"other": "text"}` (a typed answer, several lines allowed), both on a
multi-choice tab, or `{"spoken": "the second one"}`. Files for a typed answer
are attached exactly as the panel does: `[Image #1] text [attached: path]`.

The daemon reads the dialog first (nothing is typed if the questions changed
since they were shown), then, for each tab, checking the screen after every
key:

1. Goes to the tab (Right/Left, compared by its question text), first
   stepping off typed text if the cursor is in it (Up).
2. Single choice: the option's number (Claude picks it and moves on; if it
   only moved the cursor, Enter). A typed answer: the number of "Type
   something", then the text is pasted (with Enter).
3. Multi-choice: each option's number until exactly the wanted ones are
   ticked; a typed answer: down to its row, paste, Up off it, its number to
   tick it.
4. Submit: to the review tab; it must not warn that a question is
   unanswered, and must show every answer given; then "Submit answers".
   Never blind: anything else stops it.

   The look since 2.1.355 takes keys in another way. On the row for own words
   ("Type something else") every key but Up, Down and Enter is typed, also while
   it is empty, and neither from there nor from `Next` do Left and Right go to
   another tab: the cursor goes up to an option first. Words that stand there
   already may be the user's: nothing is typed behind them. The pasted words are
   ticked at once. On the review tab a number sends at once, so it takes Enter,
   with the cursor on "Submit answers", after each tab's answer was compared
   with its own line. One question of several choices has no review tab: `Submit`
   under its options, once the ticks are as wanted. In a low window the cursor
   walks to an option that is out of sight before it is chosen.
5. Menus (permission, plan, Codex): the option's number, and Enter if the
   number only moved the cursor; done when the prompt is gone. Claude Code's
   permission prompt takes the number at once, so one that still shows is
   waited for first: its screen may be slow. One whose start is out of sight
   gets no Enter at all.

What was answered in the dialog already stands: answers for tabs it shows
answered are left out, and the keys start from the tab it is on. When every
answer given was for such a tab, nothing is typed and the answer says so
("Nothing was typed: … answered in its terminal already"); with every tab
answered there, `"answers": []` with `submit` only submits. The tower never
answers a dialog itself (`auto`) once the user is in it (a tab answered
there, or the dialog on another tab than it opened on): it becomes the
user's card, without a word.

On any surprise it stops and says where (`status: failed`, `error`), and
the user can finish in the terminal. When they do (or answer it there in
the first place), the radar sees the session go on: the set closes, its
decision closes as answered, the record says "Answered in <space ›
session>: <what the screen shows was chosen>", and no key the tower was
about to press goes in (the driver's keys stop once the set is closed).
Text is typed with `hc send` without
the tower's terminal identity, so it goes in as it is (from a terminal hc
would wrap it in a note saying who sent it), with `--` before the terminal
and the text (a reply like "- yes" isn't a flag), and without control
characters (C0, DEL, C1; line breaks and tabs stay).

One answer at a time: a set is marked `answering` in the same step that
checks it isn't already, so the phone, the panel and the tower can't type
into one dialog together, and keys for a session go in under its typing
guard (`hc::typing_within`), held while a dialog is driven or a reply is
typed. A look above that screen holds it too. Whoever
types one thing waits for that (90 seconds at most); a round that has other
sessions to look after waits five (`hc::SOON`). A
terminal that isn't free by then is left alone (`hc::NotFree`): an answer, a
message or a report waits, and goes in at a later round.

## By voice

The phone records a take and posts it to
`POST /v1/questions/{id}/voice?tab=N` (or transcribes with
`/v1/transcribe` and posts the text to `/v1/questions/{id}/interpret`): the
answer is `{"heard": "...", "choice": {"options": [1], "other": null}}`.
"The second one", "zweite", "number 3", "the last one" or an option's name
pick options ("first and third" on a multi-choice tab); anything else is a
typed answer. The app shows it and the user confirms (it isn't sent by
itself).

## Notices

Questions go through the brain: the user hears only escalated ones, in one
sentence with the tower's pick, once per decision: at `tower tell
decisions|results` a session that joins a decision
says nothing (at `everything` each set is said, as before). Other blocked sessions (and dialogs the tower
can't read) get the notice from herdr-core's status line, in a sentence: "The orb session asks: Which
database should the app use?", "… asks to run touch /tmp/x", "… has a plan
ready for you to approve", "… asks to edit login.rs"; just "… needs you"
when there is nothing to say. Focus still holds news from other spaces.

## What's reliable, and what isn't yet

- Tried live, end to end (the driver): Claude Code's three-tab questions (a single
  choice, a multi-choice with a typed answer, a two-line typed answer, then
  Submit), a Claude Code permission prompt and a Codex approval (both
  answered "No").
- From real screens but not driven live: the plan approval (driven like the
  permission prompt), one-question dialogs.
- Not tried live yet: the brain's decisions (auto-answer, escalate) and
  plain-text questions from a real finished turn; they are covered by tests
  with real finished messages (`finished-messages.json`) and fixtures.
- Dialogs on other machines don't get question sets yet (their screens
  aren't read); their plain-text questions do (read from the screen).
- "Chat about this", Claude's "Tab to amend" and a plan's "Tell Claude what
  to change" with text aren't offered: those are for the terminal.
- New Claude Code or Codex versions may draw their dialogs differently; the
  reader then finds no set (the old way still works), and the fixtures show
  what to update.
