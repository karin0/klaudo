# Klaŭdo

Posts a Claude Code session's turns to a Telegram private chat or group and types the
replies you send there into the session's terminal, so a long turn can be left alone,
followed on the phone, and answered from there.

Klaŭdo is Esperanto for Claude, spelled `klaudo` in commands and paths.

## Installation

`./check.sh` builds `target/release/klaudo`, which needs a Rust toolchain, Node and pnpm.

```sh
sudo ln -s "$PWD/target/release/klaudo" /usr/local/bin/klaudo
mkdir -p ~/.config/klaudo
ln -s <file holding the token> ~/.config/klaudo/env
ln -s <config> ~/.config/klaudo/config.toml
systemctl --user enable --now "$PWD/klaudo.service"
```

Merge `settings.json` into `~/.claude/settings.json`. It takes over the status line and
denies `AskUserQuestion`, so a session asks its questions in text that a reply answers.
After a rebuild, restart the daemon with `systemctl --user restart klaudo`.

The daemon runs `claude` in windows of the tmux session `klaudo`, through tmux's
`default-shell` as a non-interactive shell, so `claude` has to be on the `PATH` of such a
shell. The native installer's `~/.local/bin` is often added only by an interactive
shell's startup file. A restart of the daemon kills a tmux server that the daemon
started, with every session it holds, so start the server under a unit of its own
ordered before the daemon.

## Configuration

The bot's token is the one secret, so it has a file of its own,
`$XDG_CONFIG_HOME/klaudo/env`, which holds `BOT_TOKEN=<token>` and nothing else. Every
other setting is in `$XDG_CONFIG_HOME/klaudo/config.toml` beside it:

```toml
# The one person answered, whose private chat with the bot has the same id.
user = 7
# A switch letting Claude commit and push for a guest.
guest_push = false
# How long a window the daemon opened stays open while its session idles.
idle_hours = 6
# The program `/attach` runs, with 10 seconds to finish. Without it, `/attach` is left
# out of the command menu.
attach_command = "/home/me/bin/attach"
# The program `/issues` runs in the project's directory, with 10 seconds to finish.
# Without it, `/issues` is left out of the command menu.
issues_command = "/home/me/bin/issues"
# The skills of the command menu listed a second time, as their commands followed by
# `_compact`, which type `/compact` once the skill's turn ends with an answer. A name that
# no skill of the menu has stops the daemon at start.
compact_after = ["save-notes"]
# The address the review page is served on.
web_listen = "127.0.0.1:8080"
# Where the Bot API is reached, such as a local Bot API server.
api_base = "https://api.telegram.org"

# A group, the absolute directories of the projects whose terminal-started turns go
# there, and its guests, who are answered there alone, on the sessions of its projects.
[[chats]]
id = -1001
projects = ["/srv/a", "/srv/b"]
guests = [42, 43]

[[chats]]
id = -1002
projects = ["/srv/a/c"]
```

Only `user` is required. A directory belongs to the group listing the deepest project
that holds it, or to the private chat when no group lists one, and its sessions post and
are reached in that chat alone. A change applies after a restart. A message Klaŭdo
ignores is logged with its chat's and sender's ids, so `journalctl --user -u klaudo`
shows what to write here. `RUST_LOG` in the daemon's environment filters the log, such as
`info,telegrafo=trace` to log every polled update.

Whoever can type into a terminal can do as much as its shell, so who the `guests` of a
group are and which `projects` it lists is the boundary of what a guest can do.
[docs/chat.md](docs/chat.md) describes what the daemon adds to a guest's prompts, and an
`attach_command` for a phone running Termux and an `issues_command`.

The review page needs a main Mini App, which BotFather sets up, and the daemon stops at
start without one. Telegram opens a Mini App only over HTTPS, so a reverse proxy forwards
the URL registered with BotFather to `web_listen`, with any path prefix stripped. The
proxy should compress the page's scripts, may cache the files the page loads, and must
keep the daemon's `Cache-Control` on the page itself.

A local Bot API server (`--local`) lifts Telegram's 20 MB limit on the files a bot can
fetch, and gives the daemon the path of a file on the server's own filesystem, so that
path has to be readable on the daemon's machine.

## Usage

A turn shows in the chat as a thread under its prompt, with the text and tool calls in
progress rewritten at its foot and the answer closing it, as
[docs/turns.md](docs/turns.md) describes. A reply to any message of a turn is typed into
that session's terminal as a prompt. A message replying to nothing goes to the most
recent session in the chat and topic it was sent in. A session that has exited is
resumed first. A photo or a file sent in the chat reaches the session as its path.

| Command | Action |
| --- | --- |
| `/new [directory]` | Open a session in a directory, or pick one from a menu. |
| `/clear` | Open a session in the same project. |
| `/resume` | Resume a recent session and move it here. |
| `/stop` | Interrupt the running turn or compaction. |
| `/background` | Move the running shell command into the background. |
| `/split` | Move the session into a topic of its own. |
| `/branch <directory> [name]` | Branch the session into a directory, a path from `~` or `/`. |
| `/rewind` | Copy the conversation up to the end of a turn. |
| `/usage` | Show the plan's limits and the session's context. |
| `/diff [directory]` | Link the unpushed changes for review. |
| `/issues [text]` | List the project's issues, or file the text as one. |
| `/attach` | Open the session's terminal on another device. |
| `/cancel` | Close the reply box an earlier message keeps opening. |
| `/exit` | End the session in every window the bot opened, so a reply resumes it on the Claude Code installed since. |

`/compact`, `/branch` without a path, and `/model`, `/effort` and `/rename` with an
argument reach Claude Code as typed. Any other message starting with a slash reaches
Claude as text, so it invokes a skill the message names. The command menu also lists your
skills in `~/.claude/skills` and Claude Code's `code-review`, read when the daemon starts.
[docs/chat.md](docs/chat.md) and [docs/topics.md](docs/topics.md) describe each command in
full.

Claude can post files to the turn's thread with `klaudo send <file>...`, and a line in
`~/.claude/CLAUDE.md` pointing at `klaudo --help` is enough for Claude to learn it.

With `web_listen` set, a file link in Claude's answer opens the file in the review page,
and a turn that changed tracked files ends with a link to its changes, where comments
on the lines go back to the session as a review, as [docs/review.md](docs/review.md)
describes.

## Caveats

While a session waits on a dialog in the terminal, such as a permission prompt, a
message to it is refused. The chat is shown the dialog as the terminal draws it, with a
button that opens the terminal on another device as `/attach` does, and `/stop` cancels
the dialog.

A session that opens a directory for the first time stops at the trust dialog. A window
whose session has not started 5 seconds after it opened shows its screen in the chat,
with a button that opens it on another device as `/attach` does. Answer the dialog once
and the directory stays trusted. A window whose Claude Code exits before the session
starts shows the chat what Claude Code printed.

In a group, the bot receives messages that are not replies to it only once privacy mode
is off in BotFather's `/setprivacy` or the bot is an admin, and it opens topics, or sets
the icon of a topic another member opened, only with the `can_manage_topics` right.

A private chat is split into topics once topic mode is on for the bot in BotFather, and
each project then gets a topic of its own. The daemon notices the change after a restart.
A topic shows 💡 as its icon while one of its sessions runs, and the default icon once
they have all exited, so a reply there resumes one.
Topic mode slows the whole private chat, so a reply to `/new` can show several seconds
later than without it.
