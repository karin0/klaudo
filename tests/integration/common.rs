use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::json;
use tempfile::TempDir;

pub const PATIENCE: Duration = Duration::from_secs(20);
/// How long a test waits for what follows the call it was watching for, so a rewrite or
/// a deletion issued right after the answer is part of what it reads.
pub const GRACE: Duration = Duration::from_millis(600);
/// How long the server holds a poll open with nothing to report. A poll answered at
/// once has the daemon ask again at once, and the connections it closes pile up in
/// `TIME_WAIT` until the machine runs out of local ports.
pub const HOLD: Duration = Duration::from_secs(1);
/// The chat is a group, so the chat and the user Klaŭdo answers are two ids. The user's
/// private chat with the bot has the user's id. This repository is the project listed
/// for the group, so a session opened here posts there.
pub const GROUP: i64 = -1001;
pub const OWNER: i64 = 7;
pub const STRANGER: i64 = 8;
/// A second group, which no test lists unless it adds it to the config.
pub const OTHER_GROUP: i64 = -1002;
/// A guest of the group in the config, so the group answers them on the sessions of the
/// project.
pub const GUEST: i64 = 9;

/// The running session of a test that last posted in topic 77 of the group after the
/// prompt `fix the parser`.
pub fn in_topic_77(root: &Path) -> &'static str {
    let id = "0123456789abcdef";
    seed_state(
        root,
        &json!([{
            "id": id,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "fix the parser", "last": {"place": {"chat": GROUP, "topic": 77}, "message": 5, "at": 0}},
        }]),
    );
    id
}

/// Reports `event` from pane `%1`.
pub fn hook_in_pane(root: &Path, event: &serde_json::Value) {
    let mut command = klaudo(root);
    command
        .env("TMUX", format!("{},1,0", root.join("tmux.sock").display()))
        .env("TMUX_PANE", "%1");
    report(command, event);
}

/// Sends `texts` one by one with `send`, each once the one before it was typed.
pub fn typed(root: &Path, texts: &[&str], send: impl Fn(&str)) {
    let log = root.join("tmux.log");
    for (sent, text) in texts.iter().enumerate() {
        send(text);
        wait_for(
            || {
                std::fs::read_to_string(&log)
                    .is_ok_and(|log| log.matches("Enter").count() == sent + 1)
            },
            "a message was never typed",
        );
    }
}

pub fn replying_to(message_id: i64) -> serde_json::Value {
    json!({"message_id": message_id, "allow_sending_without_reply": true})
}

/// One call the daemon made, as the server saw it.
#[derive(Clone)]
pub struct Call {
    pub label: String,
    /// A message's markdown, the caption of a file, or the text of a menu.
    pub markdown: String,
    /// What an uploaded file holds.
    pub document: Option<String>,
    pub reply: serde_json::Value,
    /// The message the call acts on, for a rewrite or a deletion.
    pub target: Option<i64>,
    pub chat: Option<i64>,
    /// The whole request, for what the fields above leave out.
    pub body: serde_json::Value,
    /// What the server answered with, which is what a later message replies to.
    pub id: i64,
    pub arrived: Instant,
}

/// Every call the server has taken so far, in order, for a test that asserts what did
/// not happen and so cannot wait for a call to arrive.
pub fn drained(calls: &Receiver<Call>) -> Vec<Call> {
    calls.try_iter().collect()
}

/// Consecutive rewrites of one message collapse, because how many a segment takes is a
/// matter of how fast the deltas arrived.
#[track_caller]
pub fn collect(calls: &Receiver<Call>, done: impl Fn(&Call) -> bool) -> Vec<Call> {
    let deadline = Instant::now() + PATIENCE;
    let mut made: Vec<Call> = Vec::new();
    let mut finished = false;
    loop {
        let left = if finished {
            GRACE
        } else {
            deadline.saturating_duration_since(Instant::now())
        };
        let Ok(call) = calls.recv_timeout(left) else {
            assert!(
                finished,
                "the turn stopped after {:?}",
                made.iter().map(|call| &call.label).collect::<Vec<_>>()
            );
            return made;
        };
        finished |= done(&call);
        match made.last_mut() {
            Some(kept)
                if kept.label == "editMessageText"
                    && call.label == "editMessageText"
                    && kept.target == call.target =>
            {
                *kept = call;
            }
            _ => made.push(call),
        }
    }
}

/// The daemon, knowing two sessions in the pane of the terminal `pid` runs on: one in
/// the project, which is open to guests, and one in the throwaway root, which no group
/// lists and so is closed to them.
pub fn guested(root: &Path, pid: u32) -> Daemon {
    let session = |id: &str, dir: &Path| {
        json!({
            "id": id,
            "dir": dir,
            "pid": pid,
            "started": started(pid),
            "pane": {"server": root.join("tmux.sock"), "id": "%1"},
            "idle_since": now() * 1000,
            "trail": {"prompt": "", "last": null},
            "transcript": root.join(format!("{id}.jsonl")),
        })
    };
    seed_state(
        root,
        &json!([
            session("0123456789abcdef", &project(root)),
            session("fedcba9876543210", root),
        ]),
    );
    daemon(root)
}

/// A message of the session whose id starts with `address`, as Telegram hands it back.
pub fn from_session(address: &str) -> serde_json::Value {
    json!({"message_id": 10, "text": address,
        "entities": [{"type": "code", "offset": 0, "length": 8}]})
}

/// A session the shell `script` runs on a terminal of its own, which the panes of the
/// recording tmux show, with its pid. It stays running for half a minute.
pub fn terminal(root: &Path) -> (Child, u32) {
    reporting_terminal(root, &[])
}

/// A session on a terminal of its own, as `terminal` starts, whose hooks report each of
/// `later` from inside pane `%1`, as `gated` runs them.
pub fn reporting_terminal(root: &Path, later: &[serde_json::Value]) -> (Child, u32) {
    let run = format!(
        "tty > tty; echo $$ > pid; {}exec sleep 30",
        gated(root, later)
    );
    let session = within(root, "script")
        .args(["-qc", &run, "/dev/null"])
        .env("KLAUDO", env!("CARGO_BIN_EXE_klaudo"))
        .env("SHELL", "/bin/sh")
        .env("TMUX", format!("{},1,0", root.join("tmux.sock").display()))
        .env("TMUX_PANE", "%1")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("a session on a terminal");
    let pid = root.join("pid");
    wait_for(
        || std::fs::read_to_string(&pid).is_ok_and(|pid| pid.ends_with('\n')),
        "the session never started",
    );
    let pid: u32 = std::fs::read_to_string(&pid)
        .expect("the pid")
        .trim()
        .parse()
        .expect("a pid");
    (session, pid)
}

/// The shell commands that report each of `later` through `$KLAUDO` once a file `go-N`
/// appears beside the others within half a minute, where `N` is the event's position.
pub fn gated(root: &Path, later: &[serde_json::Value]) -> String {
    later
        .iter()
        .enumerate()
        .map(|(index, later)| {
            std::fs::write(root.join(format!("later-{index}.json")), later.to_string())
                .expect("an event");
            format!(
                "timeout 30 sh -c 'until [ -e go-{index} ]; do sleep 0.1; done' && \"$KLAUDO\" < later-{index}.json; "
            )
        })
        .collect::<Vec<_>>()
        .concat()
}

/// A throwaway root holding the runtime directory the daemon binds its socket in and
/// the settings every `klaudo` process started from it reads, so a machine's own
/// settings stay out of the test. It is removed when the test drops it, which a
/// failing test does too.
pub fn prepare(name: &str) -> (TempDir, Receiver<Call>, Chat) {
    let temporary = tempfile::Builder::new()
        .prefix(&format!("klaudo-{name}-"))
        .tempdir()
        .expect("throwaway root");
    let root = temporary.path();
    let (port, calls, chat) = recorder(root.join("run/klaudo/listen.sock"));
    std::fs::create_dir_all(root.join("run")).expect("runtime directory");
    // A window the daemon opens goes to a `tmux` that records how it was called, so a
    // test never reaches the tmux server of the machine it runs on. Its session exists
    // once a `new-session` has been recorded, every pane is in it and shows the terminal
    // a `tty` file beside the log names and the text of a `screen` file there, which a
    // `kill-pane` takes away with the pane, and its
    // windows stay open until a `closed` file appears there, and their command has exited
    // once a `dead` file does. What is pasted into a pane is appended to a `typed` file there once the
    // Enter after it is pressed, through a rename that replaces the file whole, so a test
    // never reads half a message, and the Enter is logged after that. The last argument of
    // each `new-` call before the `;` that chains an option to it, the window's command,
    // is appended to a `commands` file.
    std::fs::create_dir_all(root.join("bin")).expect("binary directory");
    let tmux = root.join("bin/tmux");
    std::fs::write(
        &tmux,
        r#"#!/bin/sh
dir="$(dirname "$0")/.."
log="$dir/tmux.log"
[ "$1" = -S ] && shift 2
case "$1" in
has-session) grep -q '^new-session' "$log" 2>/dev/null; exit ;;
capture-pane) cat "$dir/screen" 2>/dev/null; exit ;;
display-message)
  [ -e "$dir/closed" ] && exit
  case "$*" in
  *session_name*) echo klaudo ;;
  *pane_dead*) [ -e "$dir/dead" ] && echo 1 || echo 0 ;;
  *) cat "$dir/tty" 2>/dev/null || echo /dev/pts/0 ;;
  esac
  exit ;;
esac
[ "$1" = load-buffer ] && cat >> "$dir/pasted"
case "$*" in "send-keys "*" Enter")
  [ -e "$dir/pasted" ] && { cat "$dir/typed" 2>/dev/null; cat "$dir/pasted"; } > "$dir/typing" &&
    mv "$dir/typing" "$dir/typed" && rm "$dir/pasted" ;;
esac
[ "$1" = kill-pane ] && rm -f "$dir/screen"
printf '%s\n' "$*" >> "$log"
case "$1" in new-*)
  for arg; do [ "$arg" = ';' ] && break; command="$arg"; done
  printf '%s\n' "$command" >> "$dir/commands"
  echo "%$(grep -c '^new-' "$log") $dir/tmux.sock" ;;
esac
"#,
    )
    .expect("a recording tmux");
    std::fs::set_permissions(&tmux, std::fs::Permissions::from_mode(0o755))
        .expect("an executable tmux");
    std::fs::create_dir(project(root)).expect("the project");
    std::fs::create_dir_all(root.join("config/klaudo")).expect("configuration directory");
    std::fs::write(root.join("config/klaudo/env"), "BOT_TOKEN=111111:secret\n")
        .expect("credentials");
    std::fs::write(root.join("config/klaudo/config.toml"), "").expect("the config");
    configure(
        root,
        &json!({
            "user": OWNER,
            "chats": [{"id": GROUP, "projects": [project(root)], "guests": [GUEST]}],
            "api_base": format!("http://127.0.0.1:{port}"),
        }),
    );
    (temporary, calls, chat)
}

/// Sets each setting of `settings` in the test's config, in place of any it held.
pub fn configure(root: &Path, settings: &serde_json::Value) {
    let path = root.join("config/klaudo/config.toml");
    let text = std::fs::read_to_string(&path).expect("the config");
    let mut config: toml::Table = toml::from_str(&text).expect("a config the test wrote");
    let toml::Value::Table(settings) = toml::Value::try_from(settings).expect("settings in TOML")
    else {
        panic!("settings are a table");
    };
    config.extend(settings);
    std::fs::write(&path, toml::to_string(&config).expect("a config in TOML")).expect("the config");
}

/// The directory the sessions of a test run in, listed for the group in the config, so their
/// turns go to the group and their heads read `project`.
pub fn project(root: &Path) -> PathBuf {
    root.join("project")
}

/// The daemon, killed when the test drops it. Its log goes to `log.txt` under the test's
/// root, which a failing test prints, since the tests run at once and the logs of their
/// daemons would otherwise mix.
pub struct Daemon {
    pub child: Child,
    pub log: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            eprintln!("the daemon's log:\n{log}");
        }
    }
}

pub fn daemon(root: &Path) -> Daemon {
    run_daemon(root, klaudo(root))
}

pub fn run_daemon(root: &Path, mut command: Command) -> Daemon {
    let log = root.join("log.txt");
    let file = std::fs::File::options()
        .create(true)
        .append(true)
        .open(&log)
        .expect("the log");
    let child = command
        .arg("listen")
        .stderr(file)
        .spawn()
        .expect("run the daemon");
    let socket = root.join("run/klaudo/listen.sock");
    wait_for(|| socket.exists(), "the daemon never bound its socket");
    Daemon { child, log }
}

pub fn klaudo(root: &Path) -> Command {
    within(root, env!("CARGO_BIN_EXE_klaudo"))
}

/// Every directory the binary resolves what it needs from point into the throwaway
/// root, its home included, and so does the first `tmux` on the path.
pub fn within(root: &Path, program: &str) -> Command {
    let path = std::env::join_paths(std::iter::once(root.join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .expect("a path");
    let mut command = Command::new(program);
    command
        .env("PATH", path)
        .env("HOME", root.join("home"))
        .env("XDG_RUNTIME_DIR", root.join("run"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"))
        .env_remove("TMUX")
        .env_remove("TMUX_PANE")
        // What Claude Code hands every hook of a session in the terminal.
        .env("CLAUDE_CODE_ENTRYPOINT", "cli")
        .env_remove("CLAUDE_CODE_SESSION_ID")
        .env_remove("RUST_LOG")
        .stdin(Stdio::piped());
    command
}

pub fn hook(root: &Path, event: &serde_json::Value) {
    report(klaudo(root), event);
}

/// What Claude Code hands a session's status line.
pub fn status(root: &Path, input: &serde_json::Value) {
    let mut command = klaudo(root);
    command.arg("status");
    report(command, input);
}

pub fn report(mut command: Command, event: &serde_json::Value) {
    let mut client = command.spawn().expect("run the hook");
    client
        .stdin
        .take()
        .expect("stdin")
        .write_all(event.to_string().as_bytes())
        .expect("write the event");
    assert!(client.wait().expect("wait").success(), "the hook failed");
}

#[track_caller]
pub fn wait_for(ready: impl Fn() -> bool, complaint: &str) {
    let deadline = Instant::now() + PATIENCE;
    while Instant::now() < deadline {
        if ready() {
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    panic!("{complaint}");
}

pub fn recorder(socket: PathBuf) -> (u16, Receiver<Call>, Chat) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    let (sender, receiver) = channel();
    let chat = Chat {
        socket,
        ..Chat::default()
    };
    let sending = chat.clone();
    std::thread::spawn(move || {
        for (id, stream) in (1..).zip(listener.incoming()) {
            let stream = stream.expect("accept");
            let (sender, sending) = (sender.clone(), sending.clone());
            // A held poll answers on its own thread, so the calls behind it go through.
            std::thread::spawn(move || answer(stream, id, &sender, &sending));
        }
    });
    (port, receiver, chat)
}

/// Every update the chat has had, the first numbered 1. A poll hands over those from its
/// offset on, so an update the daemon never confirmed reaches the next daemon too.
#[derive(Clone, Default)]
pub struct Chat {
    pub updates: Arc<(Mutex<Vec<serde_json::Value>>, Condvar)>,
    /// Every chat action the daemon sent, with when it arrived. An action leaves nothing
    /// a later call acts on, so it stays out of the calls a turn made.
    pub actions: Arc<Mutex<Vec<(Instant, serde_json::Value)>>>,
    /// Every command menu the daemon registered. Registering runs beside the turns and
    /// may finish after any of their calls, so it stays out of the calls a turn made.
    pub menus: Arc<Mutex<Vec<serde_json::Value>>>,
    /// How long each `setMyCommands` is held before it is answered.
    pub commands_held: Arc<Mutex<Duration>>,
    /// Whether `getMe` tells of the bot's main Mini App.
    pub main_app: Arc<AtomicBool>,
    /// Whether `getChat` tells that the group is a forum.
    pub forum: Arc<AtomicBool>,
    /// Every topic icon the daemon set. An icon follows the sessions running rather than a
    /// turn, so it stays out of the calls a turn made.
    pub icons: Arc<Mutex<Vec<serde_json::Value>>>,
    /// Whether `editForumTopic` is refused, as it is in a group where the bot lacks the
    /// right, and each topic icon refused so far.
    pub icons_refused: Arc<(AtomicBool, Mutex<Vec<serde_json::Value>>)>,
    /// The daemon's socket, which `settle` asks on.
    pub socket: PathBuf,
}

impl Chat {
    /// A message from the phone, as Telegram delivers it. It replies to nothing, which
    /// is what makes it a message to route by itself.
    pub fn says(&self, chat: i64, sender: i64, text: &str) {
        self.replies(chat, sender, text, &serde_json::Value::Null);
    }

    /// A reply to `replied`, a message Klaŭdo posted as Telegram hands it back.
    pub fn replies(&self, chat: i64, sender: i64, text: &str, replied: &serde_json::Value) {
        let replied = if replied.is_null() {
            serde_json::Value::Null
        } else {
            delivered(replied.clone(), chat)
        };
        self.push(json!({
            "chat": {"id": chat},
            "from": person(sender),
            "text": text,
            "reply_to_message": replied,
        }));
    }

    /// A message in topic `topic` replying to nothing, which a forum hands over as a
    /// reply to the service message that opened the topic.
    pub fn says_in(&self, chat: i64, topic: i64, sender: i64, text: &str) {
        self.in_topic(chat, topic, sender, text, false);
    }

    /// A message sent outside every topic of a private chat in topic mode, which opens
    /// topic `topic` named after it.
    pub fn opens(&self, chat: i64, topic: i64, sender: i64, text: &str) {
        self.in_topic(chat, topic, sender, text, true);
    }

    pub fn in_topic(&self, chat: i64, topic: i64, sender: i64, text: &str, implicit: bool) {
        let mut opened = json!({"name": "a topic", "icon_color": 7_322_096});
        if implicit {
            opened["is_name_implicit"] = json!(true);
        }
        self.push(json!({
            "chat": {"id": chat},
            "from": person(sender),
            "text": text,
            "message_thread_id": topic,
            "is_topic_message": true,
            "reply_to_message": delivered(
                json!({
                    "message_id": topic,
                    "message_thread_id": topic,
                    "forum_topic_created": opened,
                }),
                chat,
            ),
        }));
    }

    pub fn hold_commands(&self, held: Duration) {
        *self.commands_held.lock().expect("the hold") = held;
    }

    pub fn push(&self, mut message: serde_json::Value) {
        message["message_id"] = json!(9000);
        message["date"] = json!(now());
        self.deliver(json!({"message": message}));
    }

    /// A press on a button of `menu`, a menu the daemon posted or rewrote, as Telegram
    /// hands it back.
    pub fn presses(&self, sender: i64, menu: &Call, data: &str) {
        self.presses_in(sender, menu, data, None);
    }

    /// A press on a button of `menu` where it stands in topic `topic`.
    pub fn presses_in(&self, sender: i64, menu: &Call, data: &str, topic: Option<i64>) {
        self.presses_replying(sender, menu, data, topic, &serde_json::Value::Null);
    }

    /// A press on a button of `menu`, which replies to `replied` in topic `topic`.
    pub fn presses_replying(
        &self,
        sender: i64,
        menu: &Call,
        data: &str,
        topic: Option<i64>,
        replied: &serde_json::Value,
    ) {
        self.deliver(json!({
            "callback_query": {
                "id": "query",
                "from": person(sender),
                "message": {
                    "message_id": menu.target.unwrap_or(menu.id),
                    "date": now(),
                    "chat": {"id": menu.chat},
                    "text": menu.markdown,
                    "reply_markup": menu.body["reply_markup"],
                    "message_thread_id": topic,
                    "is_topic_message": topic.is_some(),
                    "reply_to_message": replied,
                },
                "data": data,
            },
        }));
    }

    pub fn deliver(&self, mut update: serde_json::Value) {
        self.settle();
        let (updates, arrived) = &*self.updates;
        let mut updates = updates.lock().expect("the chat");
        update["update_id"] = json!(updates.len() + 1);
        updates.push(update);
        arrived.notify_all();
    }

    /// Waits until the daemon has handled every hook reported so far, which reaches it on
    /// another thread than an update and could otherwise come after an update sent later.
    /// The daemon accepts connections to its socket in order and handles what they carry in
    /// order, so the answer to a question asked now comes after those hooks. A socket that
    /// nothing listens on leaves no hook to wait for.
    pub fn settle(&self) {
        let Ok(mut asker) = UnixStream::connect(&self.socket) else {
            return;
        };
        asker
            .write_all(br#"{"locate": {"session": null, "cwd": "/"}}"#)
            .and_then(|()| asker.shutdown(Shutdown::Write))
            .and_then(|()| asker.set_read_timeout(Some(PATIENCE)))
            .and_then(|()| asker.read_to_end(&mut Vec::new()))
            .expect("the daemon's answer");
    }

    /// The updates from `offset` on, waiting up to `HOLD` for one to arrive.
    pub fn since(&self, offset: i64) -> Vec<serde_json::Value> {
        let skipped = usize::try_from(offset.max(1) - 1).expect("an offset");
        let (updates, arrived) = &*self.updates;
        let updates = updates.lock().expect("the chat");
        let (updates, _) = arrived
            .wait_timeout_while(updates, HOLD, |updates| updates.len() <= skipped)
            .expect("the chat");
        updates[skipped.min(updates.len())..].to_vec()
    }

    pub fn act(&self, body: serde_json::Value) {
        let mut actions = self.actions.lock().expect("the actions");
        actions.push((Instant::now(), body));
    }

    pub fn actions(&self) -> Vec<(Instant, serde_json::Value)> {
        self.actions.lock().expect("the actions").clone()
    }

    /// Each topic icon the daemon set, as `(chat, topic, custom emoji)`.
    pub fn icons(&self) -> Vec<(i64, i64, String)> {
        let icons = self.icons.lock().expect("the icons");
        icons
            .iter()
            .map(|body| {
                (
                    body["chat_id"].as_i64().expect("a chat"),
                    body["message_thread_id"].as_i64().expect("a topic"),
                    body["icon_custom_emoji_id"]
                        .as_str()
                        .expect("an icon")
                        .to_owned(),
                )
            })
            .collect()
    }

    /// The command menus, in the order they were registered, once the last, the guest's,
    /// has been.
    pub fn menus(&self) -> Vec<serde_json::Value> {
        let menus = || self.menus.lock().expect("the menus").clone();
        wait_for(
            || {
                menus()
                    .last()
                    .is_some_and(|menu| menu["scope"]["user_id"] == GUEST)
            },
            "the guest's commands were never registered",
        );
        menus()
    }
}

/// User `id` as Telegram names the sender of a message.
pub fn person(id: i64) -> serde_json::Value {
    json!({"id": id, "first_name": "Alice \"Al\"", "last_name": "Liddell"})
}

/// `message` in `chat` with the fields Telegram puts on every message it delivers, where
/// the test left them out.
pub fn delivered(mut message: serde_json::Value, chat: i64) -> serde_json::Value {
    let fields = message.as_object_mut().expect("a message");
    fields.entry("message_id").or_insert(json!(1));
    fields.entry("date").or_insert(json!(now()));
    fields.entry("chat").or_insert(json!({"id": chat}));
    message
}

pub fn seed_state(root: &Path, sessions: &serde_json::Value) {
    std::fs::create_dir_all(root.join("state/klaudo")).expect("state directory");
    std::fs::write(root.join("state/klaudo/state.json"), sessions.to_string()).expect("the state");
}

/// When process `pid` started, which the daemon tells it from a later one by.
pub fn started(pid: u32) -> u64 {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).expect("a running process");
    let (_, fields) = stat.rsplit_once(") ").expect("the stat of a process");
    fields
        .split(' ')
        .nth(19)
        .expect("field 22")
        .parse()
        .expect("a number")
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_secs()
}

/// The answer to a call that is not one the turn made, such as the poll that asks what
/// the chat said, or `None` for a call to record.
pub fn unrecorded(method: &str, body: &serde_json::Value, chat: &Chat) -> Option<String> {
    let result = match method {
        "getUpdates" => json!(chat.since(body["offset"].as_i64().expect("an offset"))),
        "sendChatAction" => {
            chat.act(body.clone());
            json!(true)
        }
        "getMe" => {
            let main_app = chat.main_app.load(Ordering::Relaxed);
            json!({"id": 111_111, "first_name": "Klaŭdo", "username": "klaudo_bot",
                "has_main_web_app": main_app})
        }
        "getChat" => json!({"id": body["chat_id"], "type": "supergroup",
            "is_forum": chat.forum.load(Ordering::Relaxed)}),
        "getForumTopicIconStickers" => json!([
            {"emoji": "💻", "custom_emoji_id": "laptop", "type": "custom_emoji"},
            {"emoji": "💡", "custom_emoji_id": "bulb", "type": "custom_emoji"},
        ]),
        "editForumTopic" => {
            let (refusing, refused) = &*chat.icons_refused;
            if refusing.load(Ordering::Relaxed) {
                refused
                    .lock()
                    .expect("the refused icons")
                    .push(body.clone());
                return Some(
                    json!({"ok": false, "error_code": 400,
                        "description": "Bad Request: not enough rights to manage topics"})
                    .to_string(),
                );
            }
            let mut icons = chat.icons.lock().expect("the icons");
            let showing = icons
                .iter()
                .rfind(|icon| {
                    icon["chat_id"] == body["chat_id"]
                        && icon["message_thread_id"] == body["message_thread_id"]
                })
                .map(|icon| &icon["icon_custom_emoji_id"]);
            // A forum refuses the icon a topic already shows.
            if showing == Some(&body["icon_custom_emoji_id"]) {
                return Some(
                    json!({"ok": false, "error_code": 400,
                        "description": "Bad Request: TOPIC_NOT_MODIFIED"})
                    .to_string(),
                );
            }
            icons.push(body.clone());
            json!(true)
        }
        // A local Bot API server gives the absolute path of the file, which the tests
        // send as its id.
        "getFile" => json!({"file_id": body["file_id"], "file_path": body["file_id"]}),
        "setMyCommands" => {
            std::thread::sleep(*chat.commands_held.lock().expect("the hold"));
            chat.menus.lock().expect("the menus").push(body.clone());
            json!(true)
        }
        _ => return None,
    };
    Some(json!({"ok": true, "result": result}).to_string())
}

pub fn answer(mut stream: TcpStream, id: i64, calls: &Sender<Call>, chat: &Chat) {
    let mut received = Vec::new();
    let mut chunk = [0; 4096];
    let (method, length, boundary, head) = loop {
        let read = stream.read(&mut chunk).expect("request");
        // A daemon killed on its way to the next request leaves nothing to answer.
        if read == 0 {
            return;
        }
        received.extend_from_slice(&chunk[..read]);
        let mut headers = [httparse::EMPTY_HEADER; 32];
        let mut request = httparse::Request::new(&mut headers);
        let httparse::Status::Complete(head) = request.parse(&received).expect("an HTTP request")
        else {
            continue;
        };
        let header = |name: &str| {
            request
                .headers
                .iter()
                .find(|header| header.name.eq_ignore_ascii_case(name))
                .map(|header| String::from_utf8_lossy(header.value).into_owned())
        };
        let method = request
            .path
            .and_then(|path| path.rsplit('/').next())
            .expect("method")
            .to_owned();
        let length =
            header("content-length").map_or(0, |value| value.parse().expect("content length"));
        let boundary = header("content-type")
            .and_then(|value| Some(value.split_once("boundary=")?.1.to_owned()));
        break (method, length, boundary, head);
    };
    let mut body = received.split_off(head);
    let arrived = body.len();
    body.resize(length, 0);
    stream.read_exact(&mut body[arrived..]).expect("body");
    let body = match boundary {
        // A photo's bytes read as text the same way on every run, which is all a test
        // compares them by.
        Some(boundary) => form(&String::from_utf8_lossy(&body), &boundary),
        None => serde_json::from_slice(&body).expect("a JSON body"),
    };

    let sent = unrecorded(&method, &body, chat).unwrap_or_else(|| {
        let sound = match method.as_str() {
            "sendRichMessage" | "sendDocument" | "sendMediaGroup"
                if body["disable_notification"] == json!(true) =>
            {
                " silent"
            }
            "sendRichMessage" | "sendDocument" | "sendMediaGroup" => " ring",
            _ => "",
        };
        calls
            .send(Call {
                label: format!("{method}{sound}"),
                markdown: body["rich_message"]["markdown"]
                    .as_str()
                    .or(body["caption"].as_str())
                    .or(body["text"].as_str())
                    .unwrap_or_default()
                    .to_owned(),
                document: body["document"].as_str().map(str::to_owned),
                reply: body["reply_parameters"].clone(),
                target: body["message_id"].as_i64(),
                chat: body["chat_id"].as_i64(),
                body: body.clone(),
                id,
                arrived: Instant::now(),
            })
            .expect("record");
        let result = match method.as_str() {
            "deleteMessage" | "setMessageReaction" | "answerCallbackQuery" => {
                json!(true)
            }
            "createForumTopic" => {
                json!({"message_thread_id": id, "name": body["name"], "icon_color": 7_322_096})
            }
            _ => json!({"message_id": id}),
        };
        json!({"ok": true, "result": result}).to_string()
    });
    // Telegram answers a refusal with the HTTP status of its code.
    let status = serde_json::from_str::<serde_json::Value>(&sent)
        .ok()
        .and_then(|answer| answer["error_code"].as_u64())
        .unwrap_or(200);
    // A daemon killed while its poll was held has left nobody to answer.
    let _ = write!(
        stream,
        "HTTP/1.1 {status} OK\r\ncontent-type: application/json\r\nconnection: close\r\ncontent-length: {}\r\n\r\n{sent}",
        sent.len()
    );
}

/// A multipart form as the JSON body the same call would carry otherwise: a field that
/// reads as JSON is that value, and anything else is its text.
pub fn form(body: &str, boundary: &str) -> serde_json::Value {
    let mut fields = serde_json::Map::new();
    for part in body.split(&format!("--{boundary}")) {
        let Some((headers, value)) = part.split_once("\r\n\r\n") else {
            continue;
        };
        let name = headers
            .split("name=\"")
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .expect("a field name");
        let value = value.strip_suffix("\r\n").unwrap_or(value);
        let value = serde_json::from_str(value).unwrap_or_else(|_| json!(value));
        fields.insert(name.to_owned(), value);
    }
    fields.into()
}

/// The port of the socket `daemon` listens on, which the kernel picked as it bound port 0,
/// since a port a test picked could be taken before the daemon bound it. The socket is the
/// one whose inode is among the daemon's descriptors and that its TCP table lists in state
/// `0A`, listening.
pub fn listening(daemon: &Daemon) -> Option<u16> {
    let pid = daemon.child.id();
    let inodes: Vec<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .ok()?
        .filter_map(|fd| std::fs::read_link(fd.ok()?.path()).ok())
        .filter_map(|target| {
            let target = target.to_str()?;
            Some(
                target
                    .strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_owned(),
            )
        })
        .collect();
    let table = std::fs::read_to_string(format!("/proc/{pid}/net/tcp")).ok()?;
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (_, port) = fields.get(1)?.rsplit_once(':')?;
        (fields.get(3) == Some(&"0A")
            && inodes
                .iter()
                .any(|inode| fields.get(9) == Some(&inode.as_str())))
        .then(|| u16::from_str_radix(port, 16).ok())?
    })
}
