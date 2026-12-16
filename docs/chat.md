# Messages from the chat

A reply to any message from a turn is typed into that session's terminal as a prompt. A
message replying to nothing goes to the most recent session in the chat and topic it was
sent in, which is resumed first when it has exited. A session is as recent as its last
message, its own or one typed into it, and the menus order sessions
and projects the same way. The last event a session reported only starts its idle time,
since a session reports events the chat never shows. A session is in its project's chat,
in the topic its last message went to, as [topics.md](topics.md) describes.

A directory belongs to one chat, the group of the config that lists its project or else
the private chat, and its sessions are in that chat alone: a turn started in the terminal
goes there, and a message from another chat that names the directory or would reach one
of its sessions is answered `<directory> belongs to another chat`. A turn a message
started is posted where the message came from. In a group, a bot in Telegram's default
privacy mode receives only commands and replies to its own messages, so an unaddressed
message reaches Klaŭdo only once privacy mode is off in BotFather's `/setprivacy` or the
bot is an admin. A channel is unsupported, since a post there carries no sender to check.

## Typing

Claude Code's own local messaging socket delivers text to a running session too, but
labels it as coming from another Claude session, to be treated as a peer's request and
never as the user's approval. That guardrail against permission laundering is why Klaŭdo
types through `send-keys`, the path a person's own typing takes.

The text keeps its newlines, quotes and non-ASCII. Telegram keeps the address of a link
and the marks of code apart from a message's text, so the daemon writes links, code and
code blocks back into the text as markdown. A reply quoting part of a message is typed
under that part, written as a markdown quote, so the session sees which words the reply
answers, while a slash command is typed alone, since it would not run under a quote. A
message whose text reached an input box gets a 👾 reaction once Claude Code takes it in,
which the hooks report for a prompt. Claude Code reports no prompt for a command of its
own or for text starting with `!`, which it runs as a shell command, so such text is
taken in once the input box no longer holds it. Claude Code empties the box as it takes
text in, even while a turn runs or a shell command has yet to exit, whereas the
transcript records such text only once it is done. `/compact` gets the reaction once it
starts, and `/branch` is answered once the branch starts, as [topics.md](topics.md)
describes. Text typed into an input box that holds a draft goes in behind it, and Claude
Code submits the two as one prompt, or nothing when they read as an unknown command.
Claude Code also leaves the text in the box past its Enter once in a while, which no
delay before the Enter was measured to prevent, so text it has not taken in a second
after it was typed has Enter pressed again while the box holds it alone. A message whose
text Claude Code has not taken in 5 seconds after it was typed is answered with the end
of the terminal's screen and a button that does what `/attach` does.

A photo or a file sent in the chat is saved under `$XDG_STATE_HOME/klaudo/files/`, and
the prompt is its caption followed by the path of each file on a line of its own, in a
code span, since Claude Code turns a paste of one image's path alone into an attachment
and reports the prompt as `[Image #N]`. Claude opens an image it names with its Read
tool. The files of an album are gathered into one prompt. The files are kept as long as
the transcripts whose prompts name them. A message carrying a file is never one of the
daemon's commands.

A dialog in the terminal drops pasted text and takes the Enter after it as its default
choice, which approves a permission prompt's tool call. So while a session waits on a
dialog, from its `Notification` to the next event it reports, a message to it is typed
nothing and answered with `/attach` and `/stop`, which reach the dialog. Claude Code words
the `Notification` of every kind of dialog as a request for permission, so the daemon
posts the end of the terminal's screen in its place, with a button that does what
`/attach` does. A dialog cancelled by Escape in the terminal reports nothing, so the
session takes no message from the chat until it next reports. `settings.json` denies
`AskUserQuestion`, whose dialog takes arrow keys and Enter, which pasted text cannot
drive, so a session asks in text that a reply answers.

Claude Code passes the name of the program running a session to its hooks in
`CLAUDE_CODE_ENTRYPOINT`, `cli` for the terminal. Only such a session is typed into the
tmux pane its hooks inherit in `$TMUX_PANE`, since a program started inside tmux hands
its pane down to the sessions it runs, which read no typing there. A message to a
running session outside tmux, such as one in an editor, has no terminal to be typed
into, so the daemon answers it with a button. Pressed by the message's sender, the
button opens a window running `claude --resume --fork-session`, which copies the
conversation into a new session and leaves the original running, and types the message
there once the branch is ready. The branch stays in the original's topic, and works on
the same files as the original.

`/stop` sends Escape to the pane of the session a message would reach while it runs a
turn, after the check a reply goes through. The turn ends with a silent `#interrupted`
message once it stops, and the thread says so when it did not. `/stop` gets a 👾 reaction
once Escape is sent, and one sent before the last one is settled sends nothing and gets
the reaction at once. A background shell survives the interrupt and starts a turn of its
own once it exits. A button on the message showing a turn would be easy to press by
mistake, so stopping takes a command. A compaction runs no turn, and `/stop` sends it
Escape as well. Claude Code records a cancelled compaction nowhere and puts `/compact`
back in the input box, so the compaction is cancelled once the box holds `/compact`
again. The daemon then clears the box with Ctrl+U, since the next message typed there
would go in behind `/compact`, and the compaction's notice, which
[turns.md](turns.md) describes, says it was cancelled.

`/background` sends Ctrl+B to the same pane, after the same check, which moves the Bash
call the turn is running into the background, as a background shell, and lets the turn
go on. The message gets a 👾 reaction once the key is sent. Ctrl+B does nothing while no
Bash call runs, so the turn shows whether a call moved.

## Windows

A reply to a session that has exited opens a window running `claude --resume` in the
directory it ran in and types the reply once it is ready. A window resuming or branching
a session sets `CLAUDE_CONFIG_DIR` to the Claude Code config directory that holds the
session's transcript when that is not the default `~/.claude`, so a session started under
another config directory, such as one logged into another account, continues there. A
new session runs under the default, since the daemon cannot tell which account it is
meant for. The daemon remembers the directories of the last thousand exited sessions,
across restarts and reboots.

A session that a program runs through the Agent SDK or print mode gets no window, so it
is neither resumed nor branched, and a message reaching it is answered with the reason.
Its conversation may hold text from strangers, which a window would run with the
terminal's settings and permissions, and the program may resume it again over the same
transcript. The daemon keeps the program each session's hooks last reported, whose
name starts with `sdk-` for such a program.

`/new <directory>` posts an anchor, and replying to it opens a window running `claude`
there with the reply as its first prompt. `/new` alone offers a menu of the chat's
projects, led by the project of the session the message would reach. A directory given
with no `~` or `/` in front is the most recent project of the chat with that name, or
else the path from home. `/clear` posts the anchor of the project of the session the
message would reach, which is the first choice `/new` alone offers, without the menu.
`tmux attach -t klaudo` reaches a session that began on the phone. A window there
whose session has been unheard from for `idle_hours` between turns is closed, to free its
memory, unless the session still has work running on between turns: a process it started,
or a background task or scheduled prompt that its last `Stop` listed, since a background
subagent reports nothing until it finishes. A reply resumes the session like any other
that exited. `/exit` closes the windows of every session there at once, so a reply
resumes each session on the Claude Code installed since, which a running session
keeps using until it exits. It leaves alone the windows the user opened, there or
elsewhere, and the sessions a program runs, and closes nothing while a session there
runs a turn or a compaction, has work running on between turns as above, or has a
prompt or compaction yet to begin, or while a window has yet to start its session, whose
first prompt would be lost.

An anchor carries `ForceReply`, which Telegram attaches only to a message being sent, so
an anchor is always a message of its own. Telegram refuses to edit a message carrying
`ForceReply`, so an anchor takes no button back to the projects. A client reopens the
reply box of a topic's latest anchor whenever the topic is entered, until a later message
of the bot there sets another reply markup, and then a message typed there goes to that
anchor's session. `/cancel` posts a message removing the markup, and so does a reply to
the anchor of `/new` or `/clear` once its window opens, since every message that anchor's
box catches would open another session. The box of another anchor sends a message
to the session just picked, so it stays until `/cancel`. The message removing the markup
has to stay, since deleting it brings the anchor's box back.

`/attach` shows the terminal of the session a message would reach on another device,
for the dialogs a reply cannot answer, such as the `/rewind` picker. It runs the program
`attach_command` names with the session's tmux pane and the socket of its tmux server as
its two arguments, and marks the message with 👾 once the program succeeds. A session
that has exited is resumed in a window first, which the terminal then shows starting.
A window the daemon opened has no session to reach until its `SessionStart`, which
Claude Code reports only after dialogs such as the one asking whether a folder is
trusted. So a window whose session has not started 5 seconds after it opened, well past
the second Claude Code takes to start, shows its screen once to the place that asked for
it, with an `Attach` button that runs the same program with the window's pane. Only
Claude Code knows why it exits before its session starts, such as a resumed session that
ended before its first turn and so left no transcript, and it prints the reason in the
window. tmux keeps such a window open until the daemon has shown its screen in a reply to
each message waiting on it, and then the daemon closes it. A session that exits as it
starts takes in none of those messages, which are shown its screen the same way. Once its
session has started, the window closes as soon as the session exits.
For a phone running Termux whose `sshd` this machine reaches as `phone`, and which
reaches this machine as `pc`, the program asks Termux to open a session running ssh back:

```sh
#!/bin/sh
exec ssh phone am startservice --user 0 -n com.termux/com.termux.app.RunCommandService -a com.termux.RUN_COMMAND --es com.termux.RUN_COMMAND_PATH /data/data/com.termux/files/usr/bin/ssh --esa com.termux.RUN_COMMAND_ARGUMENTS "'-t,pc,tmux -S $2 -u new-session -t $1 \; set-option destroy-unattached on \; select-window -t $1 \; select-pane -t $1'" --ez com.termux.RUN_COMMAND_BACKGROUND false
```

The intent is Termux's
[`RUN_COMMAND`](https://github.com/termux/termux-app/wiki/RUN_COMMAND-Intent), which
Termux takes only with `allow-external-apps = true` in `~/.termux/termux.properties`,
and whose refusal shows as a notification on the phone while `am` still succeeds. The
tmux command shows the pane in a session of its own, which shares the windows of the
pane's session and is closed once detached, so a terminal already attached there keeps
its window. Such a session starts on its lowest-numbered window, and `select-pane` stays
within a window, so `select-window` moves the session to the pane's window. Over ssh no
login shell sets a locale, so `-u` keeps tmux from drawing non-ASCII as `_`. The phone's
shell and this machine's both parse the arguments, hence the `\;` inside single quotes.
Both ssh connections need keys without a passphrase. Run inside tmux as
`attach "$TMUX_PANE" "$(tmux display -p '#{socket_path}')"`, the program is tried
without the chat.

`/issues` runs the program `issues_command` names in the directory of the session a
message would reach, since a project may keep its issues somewhere its directory alone
does not tell. Without an argument the program prints the project's issues, and with one,
the text after `/issues` with its links and code written back as markdown, it files the
text as an issue, its first line the title. The daemon posts what the program prints as
markdown under the session's head, so a reply to the list reaches the session, and a
Telegram message holds at most 4096 characters, so the program should keep the list
short. With GitHub's `gh`:

```sh
#!/bin/sh
[ $# -eq 0 ] && exec gh issue list --limit 30 --json number,title,url --jq '.[] | "- [#\(.number)](\(.url)) \(.title)"'
exec gh issue create --title "$(printf '%s\n' "$1" | head -n 1)" --body "$(printf '%s\n' "$1" | tail -n +2)"
```

## Slash commands

Of Claude Code's own commands, `/compact`, `/branch`, and `/model`, `/effort` and
`/rename` with an argument go to a session like any other message, since they run without
a dialog. Any other message starting with a slash is typed with its first word in
backticks, so Claude reads it as text and invokes a skill it names through its Skill
tool, while a mistyped command, or one opening a dialog such as `/model` alone, opens
nothing in the terminal. A command Claude Code adds later reaches Claude as text until
the list of Claude Code's commands in `src/listen/chat.rs` includes it. The daemon's own
commands other than `/new`, `/diff`, `/issues` and `/branch` with a path take no
argument, so one followed by text, such as `/resume the design`, goes to a session the
same way. The daemon lists these commands in the command menu of each person it answers,
shown to that person alone. The user's menu also lists the skills of `~/.claude/skills`,
each under `Skill:` and the first sentence of its description, and then Claude Code's own
`code-review`, since Claude Code keeps no file listing the skills it bundles. A message
reaches a skill only through Claude's Skill tool, so the menu leaves out a skill marked
`user-invocable: false` or `disable-model-invocation: true`, and it lists no more skills
than fit in the 100 commands Telegram takes in a menu. A bot command cannot hold a `-`, so the menu writes each `-` of a skill's name as
`_`, and the daemon types the command with the skill's name. The daemon reads the skills
once, when it starts, so a new skill appears in the menu after a restart. A guest's menu
lists no skill, since a skill works with the user's access.

Each skill that `compact_after` lists is listed a second time, as its command followed
by `_compact`, under `Run /<skill>, then /compact`. That command types the skill as the
skill's own command does, and once the skill's turn ends with an answer the daemon types
`/compact`, so a skill that prepares a conversation for its compaction takes one message
and can still run alone. Claude Code would keep a `/compact` typed during a turn in its
queue, where Escape starts the compaction at once instead of cancelling it, so the daemon
types it only once no turn runs and no prompt waits for one. A message sent while the
skill runs therefore goes ahead of the compaction, and a turn that is interrupted or
fails before the compaction starts drops it, the skill's own turn included. The
compaction answers the message that asked for it. The skills are named in the config, since
compacting is how the daemon delivers the skill and the skill itself works the same in a
terminal. A name that no skill of the menu has, or a command it makes that is longer than
the 32 characters of a bot command or already taken, stops the daemon at start, so
renaming a skill cannot quietly end its compactions.

## Guests

Only the `user` of the config is answered, in its groups or in that person's private chat
with the bot, and the `guests` of a group, in the groups that list them alone. A guest
thus reaches only the sessions and directories of the projects of the group they write
in, whichever message, anchor, menu or button names them. Whoever can type into a
terminal can do as much as its shell, so the grant itself, who and which projects, is the
boundary. Within it, the daemon types each guest's text inside a `<guest>` tag that names
the guest and lists the files they sent with it. The rules for guests, a
`<system-reminder>` that says how to address a guest and limits Claude to routine
development in the session's directory, away from the files outside it other than the
toolchain's and the ones a tag lists, the system's state and the local network, go before
the tag whenever the conversation in the session's transcript, which a rewind cuts back,
holds no prompt opening with them since its latest compaction. A prompt typed just before
an automatic compaction carries the tag alone, so the rules ask every summary to keep
them verbatim, which the summaries of compactions after guests' prompts have done even
without that request. Each `@` a guest writes reaches the terminal as `&#64;`, since
Claude Code would attach the file it names before Claude reads the rules. A guest's
`/compact` and `/branch` are typed as they were sent, since compacting and branching are
routine work. Either with arguments goes inside the tag, since instructions to `/compact`
would write the summary every later turn reads, and `/branch` with a path is refused to
them. Their other slash commands go inside the tag, so Claude Code reads them as text,
which keeps `/model`, `/permissions` and the like out of a guest's reach. `/attach` would
hand over the terminal itself, and `/issues` runs a program with the daemon's own access,
so a guest's menu leaves them out and the daemon refuses them to guests.

`guest_push`, set to `true`, adds to the rules that Claude may create commits and push
them for a guest. Telegram gives no email, so Claude asks the guest for the name and
email that a `Co-Authored-By` trailer on each of their commits credits.
