# Turns in the chat

A turn opens with its prompt, silent and in a quotation that shows its first lines until
tapped, and every later message of the turn replies to it, so the chat reads as a thread
per turn. A prompt Klaŭdo typed is already in the chat as the message that asked for it,
and its turn threads under that one. A prompt submitted in the terminal during a turn is
posted at once and queued, and the next turn takes the oldest queued message. Claude Code
may instead take queued prompts into the running turn, or run several as one turn, and
only the transcript records either, so the daemon drops from its queue each prompt the
transcript shows taken in, matched by its text. Editing a queued message in the terminal
tells no hook, so the pairing is by position and can attach a turn to the wrong prompt.

Every message opens with the directory Claude Code files the session's transcript under,
then `session/prompt` shortened to eight characters each. That line is the address a
reply is routed by, so a restarted daemon still routes replies to messages it never
posted.

## Segments

A turn is a sequence of segments, each an assistant message's text and the run of tool
calls it goes on to make, under that text in the same message. A run that would push
the message past Telegram's limit goes on in a message of its own. The open segment is
shown in one message at the foot of the turn, rewritten as it grows, with a status line
of a word from Claude Code's vocabulary and the elapsed time. Text growing past what that
message holds leaves it as it last fitted, and the complete segment takes its place as a
markdown file. In a group it is rewritten at most every ten seconds, because Telegram
counts a rewrite against the twenty messages a minute a bot may send there.

Telegram's message drafts would do the open segment's job in one call, and Klaŭdo was
built on them first. A draft expires thirty seconds after its last frame, no method
retires it, and clients differ on what they do when the real message arrives beside it,
from a clean transition to a duplicate to a crash. A `date_time` entity would keep the
status line's time current without rewrites, but clients show one inside a rich message
as its fallback text.

The hooks leave a turn unordered. `PreToolUse` names no message and can fire ahead of
the last deltas of the words introducing its call, the message id of `MessageDisplay`
appears nowhere else, and narration, the text the terminal shows above the tool calls of
a message, fires no hook. The transcript records the text, narration and tool calls of
each message in the order the terminal shows them, so the chat follows the transcript.
A session started in print mode with `--no-session-persistence` writes none, though its
hooks name a new transcript or that of the session it resumes. Each hook reads the flag
on the command line of the session while the session waits on it, since the session may
have exited by the time the daemon handles the event, and the daemon shows the turns of
such a session in the order the hooks report them.
A call takes its place once the transcript records it, about a tenth of a second after
its `PreToolUse` and at times seconds after, and the deltas of a message are paired with
the text the transcript records by the text they hold. What the hooks reported and the
transcript never recorded, as when the daemon restarts in the middle of a turn, joins the
turn when it ends, in the order the hooks reported it. A tool outcome arriving after
the turn moved past its run is written into the message the run became, which is why a
turn keeps its segments until it ends.

While a turn runs, the bot shows as typing in the turn's topic, and the chat list shows
that too, so a topic with a turn running stands out without being opened. A session
waiting on a dialog shows none.

The last segment keeps no message of its own: the answer closing the turn carries its
text, and the message showing it is taken back once the answer is posted. A turn that
ends on a run keeps that last message, and the answer repeats its text. Only the answer
and a `Notification` make a sound, and only the answer carries the `#claude` tag.

`/compact` runs no turn, so the compaction is the answer to it, tagged
`#claude #compact`. A compaction Claude Code starts itself is a silent `#compact` message
in its turn's thread. Both quote the summary and the reasoning ahead of it, folded. The
summary can take minutes, so a silent notice in the same thread says the conversation is
compacting from the compaction's start, and the summary takes its place. Claude Code
records a failed `/compact` only in the transcript, as a system entry following the
command's own, which the daemon reads while the compaction runs, and the error rings as
a `#claude #compact #failed` message in the notice's place. A compaction cancelled in the
terminal fires no hook and is recorded nowhere, so the session's next prompt, tool call,
turn end or compaction, none of which Claude Code reports while it compacts, rewrites
the notice to say the compaction ended without a summary, as the session's end does.
The transcript keeps only the summary, so the hook also appends each compaction's whole
output, with its time in Unix milliseconds and its trigger, as a line of JSON to
`$XDG_STATE_HOME/klaudo/compactions/<session_id>.jsonl`.

## Tool calls

A run of tool calls is a line per call:

● **Bash**  run the tests **4s**
⎿ `cargo test`
⎿ test result: ok. 58 passed
× **Bash**  lint everything **2s**
⎿ `cargo clippy`
⎿ Exit code 1
○ [Explore] **Grep**  `fn seal`

A finished call sums up its output in a line, as Claude Code's terminal does: the lines
a file read or an edit changed, or the files a search matched. A command shows the last
five lines it printed, and a failure the first five lines of its error, while they stay
in view as the next paragraph describes. An MCP tool follows no schema Klaŭdo could read
a subject or a summary from, and its arguments and output are usually what a reader
opens the call for, so its call shows both nearly whole.

While a run is the open segment, the calls from the first one still running to the end
stay in view, or else the latest call alone, since they are what a reader follows a turn
by, and their commands and summaries read more than twice as far as the others', which
show one line of what a command printed or an error said. The calls ahead of them, and
every call of a run the turn has moved on from, fold into one expandable quotation once
everything they show together runs past 120 characters, three lines of a phone's screen.

## Files from a session

`klaudo send <file>...` posts the files as documents in the thread of the turn that ran
it, up to ten per album, the first captioned with the head so a reply to it reaches the
session. Claude Code puts `CLAUDE_CODE_SESSION_ID` in the environment of every command
it runs, which is how the command finds its session. Run elsewhere, it sends to the chat
of the directory it runs in. The command asks the daemon where the files go and uploads
them itself, so its exit status says whether every file arrived.

## Rich messages

A message is posted with `sendRichMessage` and rewritten with `editMessageText`, both
carrying the body in `rich_message.markdown`. Bot API 10.1 added the method in June
2026, and its markdown is a dialect of its own, documented at
<https://core.telegram.org/bots/api#rich-message-formatting-options>. Claude Code answers
in CommonMark, which Klaŭdo posts with escapes only where the dialect reads it
differently, and Klaŭdo escapes the markdown in every other sentence a person or a tool
wrote.

A body too long for a rich message goes whole as `message.md`, a document captioned with
its title, so a reply to it reaches the session as a reply to any message does. Clients
render a markdown file in their in-app browser, where the desktop client shows HTML tags
as their source, so the folded quotations stay within a rich message. The body stays one
file because splitting it over rich messages would need a parser of the dialect to find
where no construct is left open, as a `<details>` holding blank lines is, and a code
block, whose text Telegram does not parse, scrolls sideways on every line.

A call Telegram rejects with a rate limit or its own failure is retried up to three
times, so a message can arrive late, or twice when the answer to an attempt was lost. A
rate limit naming a wait past 30 seconds fails the call at once.

## Usage figures

`/usage` answers with the plan's limits and the context of the session a message would
reach, from the newest figures the sessions' status lines reported. Each Claude Code
config directory holds a login of its own, which may be to another account, so the
limits are those of each config directory whose sessions reported any, each under the
name of its directory once there are several. Claude Code draws
`/usage` as a dialog that takes every key until dismissed, which is why the daemon answers
it. The message showing a running turn and the answer closing it end with the same
figures on two lines, each a code span:

```
$1.23 · 1% 3h30m · 56% 2d14h
45.6k/1m 99% · Opus 5.5 high
```

The first line is the session's cost and the limits of its config directory. The second
is the session's context, and its model and effort, which a `/model` or `/effort` sent in
the chat changes. A phone wraps a code span past about 37 characters, which is why the
cost stands beside the limits, and Telegram draws every space outside a code span at one
width, so the monospace font is what keeps the ` · ` between the figures wide enough to
tell them apart. `99%` is
the share of the turn's first call that Claude Code's transcript shows read from the
prompt cache.
Later calls of a turn follow within seconds and nearly always hit the cache, while the
first one misses it once the cache has expired since the turn before.

`$1.23` is what the session's calls, its subagents' included, would cost at the API's
list prices, except the call that compacts the conversation, which the transcript does
not record. The daemon reads a transcript from where it ended when the daemon first
heard of the session, since the transcript of a long conversation runs to tens of
megabytes, so the cost starts over when the daemon restarts or the session is resumed.
Anthropic does not publish how a plan's limits are spent, so the figure only compares
turns and sessions with each other. The prices are written in the code, since the few
models Claude Code runs change seldom, and a session that called a model missing from
them shows no cost from then on. A session in the VS Code extension draws no status
line, so its figures leave out the model and show its context as the tokens alone, which
the transcript records of each call.
