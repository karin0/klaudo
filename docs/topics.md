# Topics and sessions

A private chat is split into topics once topic mode is on for the bot in BotFather, and
a group is when it is a forum. In a private chat in topic mode, a message sent outside
every topic opens a topic of its own, unless it replies to a message there. A topic
reaches only its own sessions, so a message sent outside every topic by mistake reaches
no session. The daemon reads which chats are split into topics once as it starts, so
turning topic mode on or off applies after a restart. Topic mode slows the whole private
chat. A reply to `/new` shows several seconds later where topic mode is on than where it
is off.

A session is in its project's chat, in the topic its last message went to. A session
that has not posted there yet takes the topic of the most recent session of its project,
so a new session of a project stays in its topic. In a chat split into
topics, a session new to the daemon that no message from the chat started, in a project
with no session standing in a topic, opens a topic named after the project's directory,
which the project's later sessions inherit. A session that stood outside every topic of
its project's chat, or in another chat, moves the same way when the terminal or the
Agent SDK resumes it, so a session resumed for every turn leaves the place it held
before the chat was split. A running session that a change to the config left in another
chat than its project's moves when the daemon starts.

`/split` opens a topic for the session a message would reach, named after its latest
prompt, and moves the session there the way `/resume` does. Claude Code's `/branch`
starts a new session, the branch. Where `/branch` was sent from a topic, the daemon opens
a topic for the branch under the name Claude Code gave it, or else its latest prompt, and
answers `/branch` with a link to that topic. Elsewhere it answers with the branch's head,
which the next reply reaches. `/branch <directory> [name]` makes the branch in a
directory under the name. Claude Code's own `/branch` takes the name alone, so the daemon
reads only a path from `~` or `/` as a directory, and opens a window there running
`claude --resume --fork-session`, while the session it branched from goes on in its own
terminal. A branch made in the terminal stays in the topic of the session it branched
from. A session in a topic opened for it still counts toward the topic it left, so a new
session of its project goes there, and a topic opened for a session stays its own. In a group,
Telegram lets the bot open a topic only with the `can_manage_topics` right.

A topic shows 💡 as its icon while a session that stands in it between turns runs, and
the default icon once none does, so the list of topics tells where a reply resumes a
session. Changing the icon posts nothing in a private chat or a forum, and moves the topic
in no list of a private chat, as measured. Telegram does not tell which icon a topic shows, so the daemon writes the
topics it gave 💡 to `icons.json` beside `state.json`, once Telegram has changed each. As
it starts, it gives 💡 to the topic of each running session and the default icon to each
other topic listed there, and afterwards it changes icons only once the topics where a
session runs change. A topic whose icon Telegram failed to change, such as one another
member opened in a group where the bot lacks `can_manage_topics`, is tried again then.

`/resume` goes straight to the sessions of the project the message would reach, with a
button back to the menu of projects, which it offers first when the message reaches no
session. The anchor it posts replies to the last message the session left, since a
private chat has no link to a single message. The anchor moves the session to where it
is posted, without a reply: a running turn goes on there under the anchor, leaving what
it already posted behind, and so does every later one. Prompts already queued in the
terminal stay where they were posted, since their turns reply to them.

## Rewinding

`/rewind` copies the conversation of the session a message would reach into a new
session, up to the end of the turn of the message it replies to. Claude Code's own
`/rewind` picker goes back to before the prompt picked, but a prompt sent from the chat
is the sender's own message, which carries no head to reply to, so a reply picks the
answer it was given and keeps it. A message that names no turn, such as one replying to
nothing, keeps the conversation up to the end of its latest compaction, which is also
what a reply to the compaction's summary keeps. The copy's head is posted where the
message was sent, over the first prompt left out, as the picker hands that prompt back,
so a reply resumes the copy there and the original stays as it was. A copy wanting a
topic of its own takes `/split`. Only the conversation goes back, so the copy works on
the files as they are.

Claude Code's `/rewind` picker takes only arrow keys, and `--resume-session-at`
truncates a resumed conversation only in print mode, so the daemon writes the
transcript of a rewound copy itself. The daemon keeps the transcript path each
session's hooks named, since a session that has exited reports none.
