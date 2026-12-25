# How an answer of the user's can end, and who hears of it

The rule: no answer of the user's is thrown away without somebody hearing of
it. Each way one can end has a row here, with the test that holds it. A change
to how answers are typed, looked for, kept or shown is held against this list,
and a new way to end gets a row and a test of its own.

The code: `src/daemon/asks.rs` (typing, waiting), `src/daemon/asks/landed.rs`
(whether it is in its session), `src/daemon/askback.rs` (words read first),
`src/daemon/decisions/unheard.rs` (what nobody got). "Record" is a line in the
history; "note" is said to the user (`tower history` keeps it too).

## A. At the door: nothing was typed

| | How it ends | Who hears | Test |
|---|---|---|---|
| A1 | Pressed too soon, the card changed, it is over, answered already, or the words mean nothing on it | Whoever pressed reads why; the card is as it was | `an_answer_says_how_long_its_card_was_in_view`, `the_queue_is_read_answered_and_dismissed` |
| A2 | Typing fails before the first key | Whoever pressed reads why; the card is as it was | `an_answer_that_was_never_typed_leaves_the_card_as_it_was` |
| A3 | As A2, and it was given again meanwhile (a phone that sends twice) | The card says so, told once | the same |
| A5 | Its question isn't the last one any more: the session asks another by now, or it was answered there, settled, or its session is gone (looked at right before the keys) | Whoever pressed reads why, and never that it is answered; the words come back in a note. A tower's own: nothing for the user | `an_answer_never_goes_in_under_the_next_question`, `the_last_look_is_right_before_the_keys` |
| A6 | What its session said last can't be read, so nobody can tell whether it still asks that | Whoever pressed reads why; the card is open with the words on it, told once | `an_answer_goes_in_at_once_while_its_question_stands_there` |
| A4 | The Mac's window stops within the four seconds it holds an answer for Undo | Nothing was sent: the card is open, as it was. The words are gone with the window. Known, by reading | |

## B. In words, typed (at once, or when the turn it waited for ends)

| | How it ends | Who hears | Test |
|---|---|---|---|
| B1 | It is there | Nobody needs to; the card is over | `an_answer_that_arrived_never_brings_a_card_back` |
| B2 | It is there behind other words in the input box | Record. One word that only ends another word or a number doesn't count: then a note, though it may stand there | `an_answer_behind_other_words_is_there`, `what_the_user_typed_there_is_told_from_everything_else` |
| B3 | Nobody can tell (Codex, another Mac, a `/command`, a picture's path, after `/clear`, or Claude Code was quit and its terminal goes on) | Record, and it counts as in. On purpose: a note at each of these would be noise. While the tower that typed it runs: at a start it doesn't (D1) | questions.md, "nobody can tell" |
| B4 | It isn't there and its question is open | The card is open again with the words on it, told once | `an_answer_that_isnt_there_brings_its_card_back_with_it`, `a_card_comes_back_with_the_words_on_it` |
| B5 | It isn't there and its question is over | The words come back in one note. A session that ended is asked by the transcript it left | `a_lost_answer_comes_back_in_words_when_its_question_is_over`, `a_session_that_ended_says_by_its_transcript_whether_the_answer_came`, `a_waited_answer_whose_question_is_over_comes_back_in_words` |
| B6 | As B5, with another answer given meanwhile | Both in that note | `another_answer_to_a_question_that_is_over_comes_back_too` |
| B7 | It is there late after all | Record; its card closes again | `an_answer_that_comes_late_closes_its_card_again` |
| B8 | Herdr reports an error although the text went in | It is looked for once before anybody reads that it isn't in: there, it is B1 | `an_error_after_the_answer_went_in_is_no_lost_answer` |
| B10 | It is there, or its card came back, and a newer answer of the user's stands on that card only; then the session asks something else, or ends, or what it asked about is settled (its PR is merged) | The newer one comes back in a note. Not when they dismissed the card since, or when the answer they gave there since is in: when that one isn't either, one note has both, also when they gave it from a card as it was before the newer one stood there. Nor once the newer one was sent itself and came back. It arrives late with a newer one on its card: the card stays open for that | `a_newer_answer_that_only_its_card_had_comes_back_with_it`, `a_newer_answer_comes_back_when_the_one_after_it_isnt_in_either`, `a_start_gives_back_what_stood_on_a_card_whose_session_is_gone`, `what_stood_beside_an_answer_goes_with_the_next_one` |
| B9 | The user types `/clear` there between the noting of its transcript and the typing, and the session ends before the look | A note that it didn't go in, though the new transcript has it. Known, by reading: nothing is typed twice, and the session is over | |
| B11 | Its card came back, and they answer it again while the look for the first one has only just begun | That look is for the first one alone, and ends. The next one has a look of its own once it is typed, and is B from the start | `a_look_for_one_answer_never_takes_the_next_one` |

## C. In words, waiting for the turn's end

| | How it ends | Who hears | Test |
|---|---|---|---|
| C1 | Taken back | The card says so | `another_answer_that_waits_can_be_undone` |
| C2 | Too old, or its session went on without it, ended or is another | The words come back in a note, and the answer is in the file until then: a tower that stops in between says it at its start. A tower's own goes back to the tower, and is in the file until then too | `a_reply_that_cant_go_in_comes_back_to_whose_it_was`, `a_waiting_answer_is_in_the_file_until_they_heard_that_it_is_lost`, `a_towers_own_waiting_answer_is_in_the_file_until_the_tower_heard_that_it_is_lost` |
| C3 | The user typed the same in the terminal, or what a reader says answers it too | Record only, on purpose: the session has an answer of theirs | questions.md |
| C4 | An answer to the session's next question takes its place | The words come back in a note; a tower's own: that tower | `an_answer_that_loses_its_place_comes_back_in_words`, `a_towers_own_answer_that_loses_its_place_is_its_own_to_hear` |
| C8 | Another answer to the same question, given in the same moment from another place, takes its place | The words come back in a note | `two_answers_that_wait_at_once_lose_neither` |
| C9 | The turn it waited for ended with another question, or nobody can tell what it said | As A5 and A6; a tower's own goes back to the tower. While that isn't known yet, it waits on | `an_answer_that_waited_is_held_against_what_the_turn_said` |
| C5 | The tower starts again | It waits on; when its session is gone, the words come back in a note | `a_restart_picks_the_cards_up_where_they_were` |
| C6 | The tower stops as it takes the answer out to type it | It waits still, and is typed once after the start. Noted as going in by then, it is D | `an_answer_that_waited_is_in_the_file_until_it_is_noted_as_going_in` |
| C7 | Not a key of it goes: a side question's panel is open there, or its session began to work just then, or its restart on an update did (which waits in its turn for an answer on its way: `answer_on_its_way`), or somebody else is at its terminal (a look above its screen, or typing). (One to a session at rest too, which waited for nothing before) | It waits for that and goes in once, or it is C1 to C5. What the user did while it was tried counts: they answered in the terminal, C3 or A1; they dismissed the question, A1; they gave another answer on the card, B4 with both, and neither is typed | `an_answer_to_a_free_session_waits_for_its_panel_to_close`, `an_answer_given_while_another_finds_a_panel_is_the_one`, `a_waiting_answer_that_finds_a_panel_is_moot_once_the_user_answered_there`, `an_answer_waits_for_a_restart_that_begins_just_then`, `an_answer_waits_for_whoever_is_at_its_sessions_terminal` |

## D. The tower starts again while an answer is looked for

| | How it ends | Who hears | Test |
|---|---|---|---|
| D1 | Its session is there | It is looked for once more, then as B. When nobody can tell, nobody saw how its typing ended either: the card is open again and says that it may have gone in already, told once, and nothing is typed by itself. What they had typed before and was still being read comes back with a note that says the same | `a_restart_in_between_looks_again`, `a_start_settles_an_answer_the_last_one_was_typing`, `what_was_typed_before_an_answer_a_stop_cut_off_comes_back_with_what_is_true_of_it` |
| D2 | Its session is gone, whoever has its address by now | The transcript it left says whether it came: then record; not there, the words come back in one note, with another answer given meanwhile. Told once: not when its card had come back already. No transcript that was surely its own: record, as B3 | `a_session_that_is_over_after_a_restart_says_whether_the_answer_came`, `a_restart_gives_the_other_answer_back_when_its_session_is_gone` |
| D3 | It was a tower's own, cut off as it was typed | There: its question is over. Not there, or nobody can tell: it is the user's from then on, told as any other, with what the tower had answered on its card. Its question over: that tower hears, and the user nothing. It never has the place of what they typed on the card: that stays theirs | `a_start_settles_an_answer_the_last_one_was_typing`, `without_its_card_an_answer_leaves_a_line`, `a_towers_own_answer_that_is_lost_gives_nothing_of_the_users_back`, `a_start_reads_only_the_users_answers_for_their_cards` |

## E. With keys, on a dialog

| | How it ends | Who hears | Test |
|---|---|---|---|
| E1 | It stops half way, or somebody else is at its terminal for as long as it waits | Whoever pressed reads why; the card is open and says why, wherever it is looked at | `the_same_set_read_again_keeps_where_it_stands`, `a_card_says_why_its_answer_stopped` |
| E2 | It has a result, or the dialog is gone and its command runs | Nothing is claimed | `a_dialog_is_judged_by_its_result` |
| E3 | The dialog still stands there | The card is open again, told once | the same |
| E4 | Claude Code had refused the command by itself already | A note: it came too late, and what was asked. Not after a plain no, and not when the session has a card by then that says so (one that comes later adds that it stopped there). For a question nobody can tell why it is over (it may have been the user's own Esc): record only. What they had typed on the card before is said with it (F10), also when the session's card says the rest; not after a plain no, which is done as they meant it, nor for such a question: they may have ended it there | `a_yes_that_came_after_claude_code_refused_is_told` |

## F. Words typed on a card that are read first ("is it a question?")

Such words are nobody's until they are noted as going in, sent, or with a
tower: until then they are the card's (`Decision::nobodys`, and its questions
no tower has), and a card that is over by itself gives them back. Who has them
at each moment, and what a stop of the tower right there does:

| Moment | Who has them | The card is over by itself | The tower stops right there |
|---|---|---|---|
| Given with a press, not read first | Whoever pressed, who still waits for the reply | They read that it is over | Their screen gets no reply, and the card is open |
| Being read | The card | The user has them back | A question from the start on: a tower is asked. The card over by then: the user has them back |
| Read: a question, and no tower has it yet, or none could be reached | The card | The user has them back | Asked at the start. The card over by then: the user has them back |
| A tower has the question | That tower, and the card shows it | Nothing is said: a question about a card that is gone | The tower has it still. Stopped before that was written down: it is asked once more |
| Read: an answer, on its way to being noted or sent | The card, and the thread that carries it out | That thread says what became of them | The card says that nobody can tell whether they went in, and the user has them back. In the queue already, they go in all the same: "may not" is meant |
| Noted as going in, or waiting for the turn's end | The questions file (`Going`, `Reply`) | C and D | C5, C6, D. The card's own are dropped at the start: told once |
| In the queue | The queue's file | It is closed: they answered it | The queue sends them: G |
| They couldn't go in, and the card's line has them all | The card | The user has them back | The card has them still |
| They couldn't go in, long or with a file; or the card is over | The list of what is owed (`Owed`), kept with the cards | | Said at the start. Stopped after it was said and before that was written down: said twice |
| No session is there for the answer | `Owed`, until a tower has it | It is closed: they answered it | A tower hears at the start, and that one may have acted on it already |
| Newer words of the user's are being read | The card | The user has them back | The newer ones are asked as a question from the start on, and the user has these back |
| Another answer of the user's is being carried out | The card, which keeps how it was before (`Decision::before`) | That answer's thread says what became of it. Refused, it takes the place of nothing: the user has back what was being read, and the card has the rest again. (Not when it is refused as their first answer is there: that one has the place) | As refused. Noted as going in, it has their place. (Put into the queue in that very moment it goes in all the same, though the card is open) |
| Two answers of the user's are being carried out at once (one read first and one pressed, a double click) | As the row above, until the last of them is known | One of them is in: that has the place. Neither is, whichever is refused first: the user has it all back | As refused |
| Another answer of the user's is in, given on the card or on its question's own page (the phone's question screen) | Nobody, on purpose: they answered it otherwise | Nothing is said | Nothing is said |
| That other answer isn't in after all, or a start can't tell whether it is (D1), and its card comes back (B4, E3) | The card. What was still being read is said at once. Taken back by themselves (Undo), nothing is said, and the card has all of it | The user has them back | The card has them still |
| That other answer isn't in after all, and no card comes back (B5, B6, C2, C4, D2, E4) | The user: a note of their own beside that answer's | It is over | The other answer is looked for again at the start (D2), and both are said then. One that waited (C2) is in the file until both are said. Stopped between the two notes, or before the file has them: the other answer's is said at the start, twice at worst; what was typed before, once |
| The very same words are typed once more (in any letters, with every file the first came with) | The newer ones are those words: the first are the card's no more, whoever still reads them. Not once a tower has the question, or they are being carried out | Once, as the newer ones stand | Once, as the newer ones stand |

| | How it ends | Who hears | Test |
|---|---|---|---|
| F1 | They settle it | As above. When the user did something else with the card meanwhile, nothing is said: it was them. An answer of theirs that is refused then, or that the tower stopped on, gives the words back; so do newer words that only ask something. On hold: told | `what_the_user_does_meanwhile_wins_over_the_reading`, `a_hold_while_the_words_are_read_wins`, `words_that_another_answer_stopped_come_back_when_that_is_refused`, `words_typed_before_newer_ones_come_back_unless_those_are_the_answer`, `a_refused_answer_takes_the_place_of_nothing`, `an_answer_that_is_told_elsewhere_takes_the_place_of_nothing`, `an_answer_that_finds_its_card_over_takes_the_place_of_nothing`, `what_an_answer_took_the_place_of_is_back_when_that_is_not_in`, `a_first_answer_lost_while_a_second_goes_in_has_the_place_of_nothing`, `an_answer_they_take_back_themselves_brings_no_note`, `a_stop_while_newer_words_are_read_gives_back_the_first`, `a_second_click_that_is_refused_gives_nothing_back`, `a_stop_while_another_answer_is_carried_out_gives_back_what_it_took_the_place_of`, `two_answers_at_once_give_back_what_was_before_only_when_neither_is_in`, `an_answer_on_a_questions_own_page_takes_the_place_of_what_was_typed_before` |
| F2 | The card is over by itself before they were read | The words come back in a note, with a line in the record, which doesn't call the card answered. In a muted space and of a held card too. Asked again, the card is said again. A file that came with them is named. Not when they typed the same in the terminal (of a raised card too), answered it otherwise since, or dismissed the card | `words_on_a_card_that_is_over_meanwhile_go_back_to_the_user`, `a_dismissed_card_gives_no_words_back`, `words_come_back_in_a_muted_space_and_of_a_held_card`, `a_merge_that_goes_through_while_words_are_read_gives_them_back`, `the_record_says_what_was_not_sent`, `a_question_whose_card_gave_words_back_is_said_when_it_is_asked_again`, `the_same_words_in_the_terminal_of_a_raised_card_are_not_given_back`, `a_file_comes_back_with_its_words` |
| F3 | The card is over between reading and sending | As F2 | `words_that_find_their_card_over_go_back_to_the_user` |
| F4 | As F2, across a restart | As F2, once there is somebody to say it | `words_that_were_being_read_at_a_stop_go_back_when_their_card_is_over_at_the_start` |
| F5 | They can't go in and the card is open | The card says why, with their start. Longer ones come back in a note beside it. Short ones stay the card's, and come back in a note when it is over by itself. When it was typed and not taken, B4 says it, once | `long_words_that_cant_go_in_are_not_cut_off`, `words_read_first_and_not_taken_are_told_once`, `words_that_the_card_offers_in_a_moment_are_not_told_twice`, `short_words_that_cant_go_in_come_back_with_their_card`, `words_given_twice_and_an_error_are_told_once` |
| F6 | They ask something, no tower has the question (not yet, or none can be reached), and the card is over by itself | As F2, across a restart too | `a_question_no_tower_has_comes_back_with_its_card`, `a_question_no_tower_had_at_a_stop_comes_back_with_its_card`, `a_question_no_tower_has_is_on_the_card_that_comes_back` |
| F7 | The tower stops after they were read as an answer, before that is noted as going in | After the start the card says that nobody can tell whether they went in, and they come back in a note. Noted by then, it is C5 or D | `an_answer_the_tower_stopped_on_is_told_at_the_start`, `a_stop_on_an_answer_whose_card_was_over_tells_it_once` |
| F8 | A tower answers the card (on the user's earlier words) while newer ones are read | As F2: the newer ones come back | `a_towers_answer_leaves_newer_words_the_users` |
| F9 | The tower stops between taking words off a card and saying so | It is said at the next start | `what_is_owed_at_a_stop_is_said_at_the_next_start`, `a_lost_answer_is_in_the_file_until_they_have_it_back` |
| F10 | They answered it otherwise since, that answer isn't in after all, and its question is over | A note with what they typed before, beside the one about that answer, in every way that one can end so: B5, B6, C2, C4, D2, E4. Once, also when the answer was for several sessions and more than one didn't get it. Known, by reading: lost in one session while it is still being typed into the others (that takes over eight seconds), nothing is said, as it goes in there | `an_answer_lost_with_its_question_gives_back_what_it_took_the_place_of`, `a_restart_gives_back_what_a_lost_answer_took_the_place_of`, `a_yes_that_came_after_claude_code_refused_is_told` |
| F11 | They type the very same words once more | They are said once: a tower is asked once, and nothing comes back that it has; refused each time, one note when the card is over. Not on a merge card: each is one more thing for its PRs there, and each has its own end | `the_same_words_once_more_are_the_same_words`, `the_same_words_with_less_are_their_own`, `a_stop_while_the_same_words_are_read_again_says_them_once` |
| F12 | An answer has the place of what they typed, and fifty other cards close before it is known whether that answer is in | Their card is kept until then, a day at most: F10 can still say it | `a_closed_card_with_words_behind_an_answer_outlives_the_others` |
| F13 | They write more than the answer a card offers ("apply it, but leave the jetty out") on a card of the tower's own | Whoever carries it out reads all of it: a plan's planner, whoever looks into an update, a tower for a card that is only to be taken in. An answer that says neither yes nor no, or both, is A1. Not after a plain no to an update: it is dismissed, and what was written with it is for nobody | `what_is_written_beside_the_yes_to_a_revision_reaches_its_planner`, `what_is_written_beside_a_yes_is_read_by_whoever_looks`, `words_on_a_card_that_is_only_taken_in_go_to_a_tower`, `every_account_out_is_one_card_the_tower_answers_itself` |

## G. A raised card: its answer goes through the queue

| | How it ends | Who hears | Test |
|---|---|---|---|
| G1 | It arrived | Nobody needs to | `the_queue_is_read_answered_and_dismissed` |
| G2 | Not taken after its tries, its session gone, or parked for a week | It is kept, and a tower is told each time. So it isn't lost, and what the user had typed on the card before stays answered by it: on purpose, no note | `what_is_lost_three_times_is_not_typed_again`, `a_parked_instruction_expires_after_a_week_and_is_kept` |
| G3 | The user had told the session themselves | Record, and the tower | `what_the_user_already_told_a_session_is_not_sent_again` |
| G4 | It was for several sessions and one can't be sent it | A note names the one that didn't get it, and why, with a line in the record. (In a question set, such a session has its own card still) | `an_answer_that_only_some_sessions_got_says_which_did_not`, `words_about_prs_say_which_session_did_not_get_them`, `an_answer_that_was_not_sent_keeps_its_row_beside_a_card` |
| G5 | The card names no session | The tower that raised it last hears that the answer is its to act on; others that raised it hear who has it, as news; the user hears nothing. When no tower can take it, the user hears, with a line in the record | `an_answer_nobody_is_there_for_goes_to_the_tower_that_raised_it`, `only_one_tower_is_to_act_on_an_answer_nobody_got`, `what_a_tower_was_told_at_a_stop_is_told_again_as_such` |
| G6 | Two cards of one session are answered in the same words within ten minutes ("go on", or "try again" on two tasks that failed) | It gets both. So does a card that asks again after its answer went in and gets the same one. The same words twice on a card that asked once (a double click, a phone that sends twice, or the tower was killed before it could close the card) are one | `the_same_words_on_another_card_are_another_answer` |
| G7 | A session, or a tower, wants it out of the queue, or sent to another session. (A terminal the tower knows nobody in counts as one: it may not have looked yet) | Refused while it goes in by itself: it is told how the user takes it back. With one that is parked it can do either, as it was told of it (G2) | `no_session_takes_the_users_answer_out_of_the_queue`, `a_terminal_nobody_knows_may_have_a_session_in_it` |
| G8 | The user undoes a session or a space that the tower opened | What waits for that session goes with it, an answer of theirs too. On purpose: they ended it | |
| G9 | It is parked (G2), and the user gives it again on its card, in the same words | It is sent again in its own place, behind what already waits for that session, and starts anew. When it had arrived late after the card asked again, it is that answer, and isn't typed once more | `a_parked_answer_given_again_goes_in` |
| G10 | Its task is dropped, or closed with its request, while it waits ("try again, but …") | It isn't sent, and a note says so, with their words and a line in the record. Whoever dropped the task reads it too. Closing the space closes its requests, so the note comes then as well, also when the user closed it themselves. Not when the user dropped the task on its card, or undid the session or the space (G8) | `the_users_words_that_go_with_a_dropped_task_are_said` |

## The list this table is held against

Every way an answer of the user's comes in, and every place in the code that
ends one or puts another in its place, with its row. A new one gets a line
here first, then its row and its test.

### Ways in

`askback::given` is the one way in: it finds the card, has words read that may
ask something back, carries the answer out, and says what becomes of what they
typed before.

| Way | Goes through | Differs in |
|---|---|---|
| A card on the Mac | `given` | |
| The Mac's question window that knows no card (it names the question set) | `given` | Its card is found; with none, it is typed as it is (`past_a_card`): nothing else can have been typed on it |
| The phone, on a card (`/v1/decisions/{id}/answer`) | `given` | |
| The phone, on the question's own page (`/v1/questions/{id}/answer`) | `given` | As the Mac's window. Its reply has the codes it always had |
| By voice, on the phone (`/voice`, `/interpret`) | Text only; it is sent by one of the two above | |
| `tower answer <card, question or session>`: the user's shell, a tower on the user's word, a session | `given` | Not read first, and what they typed before stays theirs: whoever runs it need not know of it. Later: the user's word passed on by a tower |
| Said to a tower (chat, voice, `/v1/ask`, a question of the tower's own) | That tower's turn, which runs `tower answer` | As above |
| Words on a merge card | `given`, then the queue, to each PR's session | Each says something of its own: none takes another's place |
| Merge, "Merge all", the phone's merge | The PR's own two steps | No words. What was typed on the card before is F |
| A plan's question or revision, on its card | `given`, then the plan | It is kept in the plan first; its planner hears after |
| `tower plan answer` | The plan, whose card it closes | It is kept in the plan, also when no planner can be told |
| Typed in the session's terminal, or in its dialog | The transcript (`typed_there`, `said_there`, `answered_with`) | It is in already |
| A tower passes the user's words on (`tower queue`) | The queue; `relayed` settles the question | The tower's message, not a card's answer |
| The tower's own yes (`auto`, `recommend`) | `Asks::answer`, `answer_as` | Nobody's words: it takes the place of nothing they typed, and comes back to a tower |
| At a start | `restore_from`, `resume`, `going_on`, `read_again` (what a tower wrote before the stop), the queue's file | What was on its way: C5, C6, D, F4, F7, F9 |

Before all of them: a card's window holds an answer for four seconds, for
Undo. The window stopped in that time has sent nothing: A4.

### Places that end one, or put another in its place

| Where | What it does | Row |
|---|---|---|
| **The cards** (`src/decisions.rs`) | | |
| `read_words` | Words are typed: what is still being read is read no longer; the same words are these | F, F11 |
| `words_read` | They settle it, or ask something | F1, F5, F6 |
| `answers_else`, `answers_in`, `answers_not_else` | Another answer is carried out, is in, is refused | F1 |
| `other_not_in` | That other answer isn't in after all | F10 |
| `went_in`, `not_in`, `give_back` | One is in, can't go in, goes back | B, F5, F2 |
| `answer_back`, `said_there` | The card is open again; they said it there | B4, B7, C3 |
| `close`, for `answered`, `dismiss`, `session_gone`, `space_over` and each `sync_…` (and `settled`, `plan_over` in `src/daemon/decisions.rs`) | The card is over | F2, F6; dismissed or answered otherwise: nothing is said |
| `close`, past fifty closed cards | The oldest are forgotten, not one with words behind an answer that may still come to nothing | F12 |
| `stop_reading` | Undo while they are read | F, "Taken back by themselves" |
| `plan_follow` | The plan renumbered its question: the card stays, with its words | F2 when it is over |
| `cut_off`, `noted_there`, `nobody_carries_on` | A start, after a stop in between | F7, F |
| **The questions** (`src/daemon/asks.rs`) | | |
| `reply_to` | It waits for the turn's end; the one before it loses its place | C, C4 |
| `due_reply` | The turn is over: typed, or it can't be | C2, C3, C6 |
| `pull`, `take_back` | Undo | C1 |
| `typed_there` | They typed it themselves | C3, F2 |
| `close_where`, `take_out`, `settle`, `fold_waits_into_merges`, `settled_by_merge`, `relayed` | The question is over | B5, C2, F2 |
| `dismiss` | They dismissed it | F2: nothing is said |
| `restore_from` | A start | C5, D |
| **Whether it is in** (`src/daemon/asks/landed.rs`) | | |
| `type_in` | Typing fails, or Herdr says so | A2, B8, E1 |
| `back_to_wait` | Not a key of it went | C7 |
| `still_asked` (`last_look.rs`), `not_asked`, `not_sent` | Its question isn't the last one any more, or nobody can tell | A5, A6, C9 |
| `look_first`, `look_for`, `not_there` | It is there, or not | B1 to B6 |
| `type_own`, `may_be_there`, `own_card_back`, `nobodys` | A tower's own; and what a start can't tell | D1, D3 |
| `look_late`, `came_late` | It is there late | B7 |
| `first_answer_first` | Their first answer is there after all, or a tower's own (that one has the place of nothing they typed) | F, "Refused, it takes the place of nothing" |
| `words_back`, `card_back`, `over_with` | What becomes of it | B4, B5, B6 |
| `look_at_dialog`, `refused_first` | The same for keys | E2 to E4 |
| `going_on` | A start | D |
| **The queue** (`src/daemon/sendq.rs`) | | |
| `tick`, `session_round`, `expire_round` | Typed, tried again, parked, a week over | G1, G2 |
| `user_said` and its check | They told the session themselves | G3 |
| `add_as` | A user's answer again within ten minutes, in the same words on the same card, is one, unless the card asked again since | G6 |
| `cancel_by`, `retarget` | Somebody takes it out, or sends it elsewhere | G7 |
| `cancel`, for `take_back_with` in `src/daemon/decisions.rs` | Undo of a card's answer | The card is open again, with the words |
| `cancel`, for `forget` in `src/daemon/acts.rs` (Undo of a session or space the tower opened) | All that waits for that session goes with it | G8 |
| `add_as`, on a parked one | Given again on its card | G9 |
| `cancel`, for `done` in `src/daemon/agendas.rs` | A task is dropped, or closed with its request | G10 |
| Merges, fixes | They take out only what they put in | |
| **What an answer does** (`src/daemon/decisions.rs`, `answer_with`) | | |
| To a session, to several, to nobody | | G1, G4, G5 |
| "Try again" on a task that failed | The words go through the queue, as that card's | G6 |
| A plan's revision | Applied or kept; more than that is the planner's to read | F13 |
| A Claude Code update, "look into it" | A finding, with their words | F13 |
| Every account is out, "always do this", what a restart closed | Done at once. Words that say neither, or both, are refused, and the card is as it was | A1 |
| Herdr doesn't answer, the disk is full: only to be taken in | Nothing for its own answer; what they write goes to a tower | F13 |
| A dialog the tower can't read, a merge without words | Refused: it is answered in the session, or merged | A1 |

Not looked at here: decisions, questions or a queue whose file can't be read
begin empty.
