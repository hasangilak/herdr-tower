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

## B. In words, typed (at once, or when the turn it waited for ends)

| | How it ends | Who hears | Test |
|---|---|---|---|
| B1 | It is there | Nobody needs to; the card is over | `an_answer_that_arrived_never_brings_a_card_back` |
| B2 | It is there behind other words in the input box | Record. One word that only ends another word or a number doesn't count: then a note, though it may stand there | `an_answer_behind_other_words_is_there`, `what_the_user_typed_there_is_told_from_everything_else` |
| B3 | Nobody can tell (Codex, another Mac, a `/command`, a picture's path, after `/clear`, or Claude Code was quit and its terminal goes on) | Record, and it counts as in. On purpose: a note at each of these would be noise | questions.md, "nobody can tell" |
| B4 | It isn't there and its question is open | The card is open again with the words on it, told once | `an_answer_that_isnt_there_brings_its_card_back_with_it`, `a_card_comes_back_with_the_words_on_it` |
| B5 | It isn't there and its question is over | The words come back in one note. A session that ended is asked by the transcript it left | `a_lost_answer_comes_back_in_words_when_its_question_is_over`, `a_session_that_ended_says_by_its_transcript_whether_the_answer_came`, `a_waited_answer_whose_question_is_over_comes_back_in_words` |
| B6 | As B5, with another answer given meanwhile | Both in that note | `another_answer_to_a_question_that_is_over_comes_back_too` |
| B7 | It is there late after all | Record; its card closes again | `an_answer_that_comes_late_closes_its_card_again` |
| B8 | Herdr reports an error although the text went in | It is looked for once before anybody reads that it isn't in: there, it is B1 | `an_error_after_the_answer_went_in_is_no_lost_answer` |
| B9 | The user types `/clear` there between the noting of its transcript and the typing, and the session ends before the look | A note that it didn't go in, though the new transcript has it. Known, by reading: nothing is typed twice, and the session is over | |

## C. In words, waiting for the turn's end

| | How it ends | Who hears | Test |
|---|---|---|---|
| C1 | Taken back | The card says so | `another_answer_that_waits_can_be_undone` |
| C2 | Too old, or its session went on without it, ended or is another | The words come back in a note, and the answer is in the file until then: a tower that stops in between says it at its start. A tower's own goes back to the tower | `a_reply_that_cant_go_in_comes_back_to_whose_it_was`, `a_waiting_answer_is_in_the_file_until_they_heard_that_it_is_lost` |
| C3 | The user typed the same in the terminal, or what a reader says answers it too | Record only, on purpose: the session has an answer of theirs | questions.md |
| C4 | An answer to the session's next question takes its place | The words come back in a note; a tower's own: that tower | `an_answer_that_loses_its_place_comes_back_in_words`, `a_towers_own_answer_that_loses_its_place_is_its_own_to_hear` |
| C5 | The tower starts again | It waits on; when its session is gone, the words come back in a note | `a_restart_picks_the_cards_up_where_they_were` |
| C6 | The tower stops as it takes the answer out to type it | It waits still, and is typed once after the start. Noted as going in by then, it is D | `an_answer_that_waited_is_in_the_file_until_it_is_noted_as_going_in` |

## D. The tower starts again while an answer is looked for

| | How it ends | Who hears | Test |
|---|---|---|---|
| D1 | Its session is there | It is looked for once more, then as B | `a_restart_in_between_looks_again` |
| D2 | Its session is gone, whoever has its address by now | The transcript it left says whether it came: then record; not there, the words come back in one note, with another answer given meanwhile. Told once: not when its card had come back already. No transcript that was surely its own: record, as B3 | `a_session_that_is_over_after_a_restart_says_whether_the_answer_came`, `a_restart_gives_the_other_answer_back_when_its_session_is_gone` |

## E. With keys, on a dialog

| | How it ends | Who hears | Test |
|---|---|---|---|
| E1 | It stops half way | Whoever pressed reads why; the card has the error | `the_same_set_read_again_keeps_where_it_stands` |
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
| That other answer isn't in after all, and its card comes back (B4, E3) | The card. What was still being read is said at once. Taken back by themselves (Undo), nothing is said, and the card has all of it | The user has them back | The card has them still |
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

## G. A raised card: its answer goes through the queue

| | How it ends | Who hears | Test |
|---|---|---|---|
| G1 | It arrived | Nobody needs to | `the_queue_is_read_answered_and_dismissed` |
| G2 | Not taken after its tries, its session gone, or parked for a week | It is kept, and a tower is told each time. So it isn't lost, and what the user had typed on the card before stays answered by it: on purpose, no note | `what_is_lost_three_times_is_not_typed_again`, `a_parked_instruction_expires_after_a_week_and_is_kept` |
| G3 | The user had told the session themselves | Record, and the tower | `what_the_user_already_told_a_session_is_not_sent_again` |
| G4 | It was for several sessions and one can't be sent it | A note names the one that didn't get it, and why, with a line in the record. (In a question set, such a session has its own card still) | `an_answer_that_only_some_sessions_got_says_which_did_not`, `words_about_prs_say_which_session_did_not_get_them`, `an_answer_that_was_not_sent_keeps_its_row_beside_a_card` |
| G5 | The card names no session | The tower that raised it last hears that the answer is its to act on; others that raised it hear who has it, as news; the user hears nothing. When no tower can take it, the user hears, with a line in the record | `an_answer_nobody_is_there_for_goes_to_the_tower_that_raised_it`, `only_one_tower_is_to_act_on_an_answer_nobody_got`, `what_a_tower_was_told_at_a_stop_is_told_again_as_such` |
