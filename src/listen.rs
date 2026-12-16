//! The one process per machine that owns every Telegram call of every session, and the
//! only reader of the chat. It holds the calls in order per turn, and it is where a
//! message from the chat becomes keystrokes in a session's terminal.

mod attach;
mod chat;
mod diff;
mod issues;
mod price;
mod program;
mod render;
mod review;
mod rewind;
mod skills;
mod transcript;
mod turn;
mod usage;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use telegrafo::{CallbackQuery, Message, User};

use crate::config::config;
use crate::hook::{self, Event};
use crate::process::Process;
use crate::telegram::{Place, Sound, Telegram};
use crate::tmux::{self, Pane, Start};
use crate::web::{self, Links};

use chat::{ATTACH, COMMANDS, EXIT, ISSUES, tilde};
use program::Program;
use render::{code, took};
use skills::Skill;
use transcript::Transcript;
pub use transcript::transcribed;
use turn::{Ask, Closing, Compaction, POLL, Queued, Stall, Thread, Turn};
use usage::{Limits, Status, Window};

/// How long a session killed mid-turn keeps its message showing the turn as running.
/// A session that exits on its own says so, and a message from the chat checks every
/// session before it is routed.
const SWEEP: Duration = Duration::from_secs(5);
/// How long a window the daemon opened may go without its session starting, or text
/// typed as a prompt without Claude Code reporting it, before the chat is shown the
/// terminal's screen. That may be a dialog only a terminal can answer, or the text left
/// in the input box. Claude Code is ready for input within a second.
const STALL: Duration = Duration::from_secs(5);
/// How long text typed as a prompt may go without Claude Code reporting it before Enter
/// is pressed again, if the input box still holds the text. Claude Code once in a while
/// leaves a paste in the box past the Enter after it, for no cause found, while it
/// reports a prompt within a tenth of a second otherwise, in a long conversation too.
const ENTER_AGAIN: Duration = Duration::from_secs(1);
/// How many hours a session in a window the daemon opened goes unheard from between
/// turns before the window is closed, which frees its memory and leaves a reply to resume
/// it, unless `idle_hours` in the config says otherwise. Work running on between turns,
/// such as a background subagent or command, keeps the window open.
const IDLE_HOURS: u64 = 6;
/// How long the messages of an album that have arrived wait for the next. A client sends
/// an album's files in one request once they are uploaded, so they arrive together.
const ALBUM_WAIT: Duration = Duration::from_secs(1);
/// Long enough to let a restarting instance take over from one still shutting down.
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(50);
/// After a call that failed, before making it again.
const RETRY: Duration = Duration::from_secs(5);
/// A peer writes its whole request as soon as it connects, so one silent for this long
/// has stalled and would hold up every connection behind it.
const READ_WAIT: Duration = Duration::from_secs(1);
/// How many exited sessions a reply can still resume, oldest forgotten first. An entry is
/// an id, a directory and the start of a prompt, so the list stays within a few hundred
/// kilobytes.
const ENDED_MAX: usize = 1000;
/// The icon of a topic where a session is running, so the list of topics tells where a
/// reply reaches a running session and where it resumes one.
const RUNNING_ICON: &str = "💡";

/// Where the daemon's socket lives. `$XDG_RUNTIME_DIR` belongs to this user alone, so
/// without it there is no daemon to reach.
pub fn runtime_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|base| PathBuf::from(base).join("klaudo"))
}

pub fn socket_path() -> Option<PathBuf> {
    Some(runtime_dir()?.join("listen.sock"))
}

/// An event a hook forwarded, with where the session it came from lives. The server
/// and the pane belong together, so a session outside tmux carries neither.
#[derive(Deserialize)]
struct Handoff {
    #[serde(flatten)]
    process: Process,
    /// Whether the session writes the transcript its hooks name, read while the session
    /// waits on its hook, since it may be gone once the daemon handles the event.
    transcribed: bool,
    #[serde(default)]
    tmux: Option<String>,
    #[serde(default)]
    pane: Option<String>,
    #[serde(default)]
    entrypoint: Option<String>,
    event: Event,
}

impl Handoff {
    /// The pane of its session's terminal. A program started inside tmux hands its pane
    /// down to the sessions it runs, which take no typing there, so only the pane of a
    /// session in the terminal is its own.
    fn pane(&self) -> Option<Pane> {
        let (server, pane) = self.tmux.as_ref().zip(self.pane.as_ref())?;
        (self.entrypoint.as_deref() == Some("cli")).then(|| Pane::new(server, pane))
    }
}

/// What a connection to the socket carries, from a hook, from the status line, or from
/// `klaudo send` asking where a file goes.
#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Hook(Box<Handoff>),
    Status { status: Status },
    Locate { locate: Question },
}

/// The question `klaudo send` asks. It names no session when the command ran outside
/// Claude Code, which leaves `cwd` to say where the file goes.
#[derive(Deserialize)]
struct Question {
    session: Option<String>,
    cwd: PathBuf,
}

/// What the machine handles, in the order it landed: a request with the connection that
/// waits for its answer, or an update the poller read from the chat.
enum Arrival {
    Hook(Box<Handoff>),
    Status(Status),
    Locate(Question, UnixStream),
    Press(CallbackQuery),
    Chat(Message),
    Page(review::Asked),
}

/// Where the files `klaudo send` uploads go, and the caption that addresses each of them.
#[derive(Serialize, Deserialize)]
pub struct Placement {
    pub place: Place,
    pub reply_to: Option<i64>,
    pub caption: Option<String>,
}

pub fn run() {
    let directory = runtime_dir().expect("XDG_RUNTIME_DIR");
    fs::create_dir_all(&directory).expect("runtime directory");
    let lock = File::create(directory.join("listen.lock")).expect("lock file");
    if !acquire(&lock) {
        return;
    }

    // A message from before the daemon started is a backlog, and one sent since is meant
    // for this daemon, however long registering its commands takes.
    let started =
        i64::try_from(now_millis() / 1000).expect("any u64 of milliseconds fits an i64 in seconds");
    // A hook that reaches the socket leaves its event to the daemon, so the settings are
    // checked before the socket is bound.
    let telegram = Arc::new(Telegram::new());
    let (attach, issues) = (
        Program::new("attach_command", config().attach_command.as_ref()),
        Program::new("issues_command", config().issues_command.as_ref()),
    );
    let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
    let names: Vec<_> = COMMANDS.iter().map(|&(command, _)| command).collect();
    let skills: &'static [Skill] =
        skills::read(&home.join(".claude"), &names, &config().compact_after)
            .unwrap_or_else(|error| panic!("compact_after: {error}"))
            .leak();
    let (commands, guests) = menus(&attach, &issues, skills);
    let path = directory.join("listen.sock");
    let _ = fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("bind");
    let (landed, arrivals) = channel();
    let poller = Arc::clone(&telegram);
    let updates = landed.clone();
    std::thread::spawn(move || poll(&poller, &updates, &commands, &guests, started));
    let kept = crate::state_home();
    fs::create_dir_all(&kept).expect("state directory");
    let page = config().web_listen;
    let lists = Arc::new(web::Lists::new(kept.join("links")));
    if let Some(listen) = page {
        let server = TcpListener::bind(listen)
            .unwrap_or_else(|error| panic!("web_listen {listen}: {error}"));
        let (telegram, landed, lists) = (Arc::clone(&telegram), landed.clone(), Arc::clone(&lists));
        std::thread::spawn(move || review::serve(server, telegram, landed, lists));
    }
    std::thread::spawn(move || read(&listener, &landed));
    // The hooks reaching the socket meanwhile wait in `arrivals`, and nothing could be
    // sent while Telegram is out of reach anyway.
    let bot = answered(|| telegram.me());
    let app = page.map(|_| main_app(&bot, lists));
    let topical = answered(|| telegram.topical(&bot));
    let icon = running_icon(&telegram, &topical);

    let running_file = kept.join("state.json");
    let running: Vec<Running> = load(&running_file);
    let ended_file = kept.join("ended.json");
    let ended = load(&ended_file);
    let icons_file = kept.join("icons.json");
    let shown = load(&icons_file);
    let files = kept.join("files");
    fs::create_dir_all(&files).expect("files directory");
    let mut machine = Machine {
        telegram,
        sessions: running.into_iter().map(Session::restored).collect(),
        opening: Vec::new(),
        ended,
        swept: Instant::now(),
        idle: config().idle_hours.unwrap_or(IDLE_HOURS) * 60 * 60 * 1000,
        running_file,
        ended_file,
        files,
        albums: Vec::new(),
        limits: BTreeMap::new(),
        attach,
        issues,
        guest_push: config().guest_push,
        skills,
        app,
        topical,
        icon,
        shown,
        icons_file,
        lit: BTreeSet::new(),
    };
    // Whatever exited while nothing was listening.
    machine.sweep();
    machine.rehome();
    machine.lit = machine.running_topics();
    machine.paint(&machine.lit | &machine.shown);
    loop {
        let arrival = match machine.due() {
            Some(at) => arrivals.recv_timeout(at.saturating_duration_since(Instant::now())),
            None => arrivals.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match arrival {
            Ok(arrival) => machine.arrival(arrival),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => panic!("the reader stopped"),
        }
        machine.tick();
        machine.mark();
    }
}

/// Reads each connection to its end as it lands and queues what it carried, so a
/// Telegram call holding the machine holds up no hook. A request of any size arrives
/// whole, and only a question keeps its connection, to be answered on it.
fn read(listener: &UnixListener, landed: &Sender<Arrival>) {
    for connection in listener.incoming() {
        let mut connection = match connection {
            Ok(connection) => connection,
            Err(error) => {
                log::error!("accept: {error}");
                continue;
            }
        };
        connection
            .set_read_timeout(Some(READ_WAIT))
            .expect("read timeout");
        let mut request = Vec::new();
        if let Err(error) = connection.read_to_end(&mut request) {
            log::error!("arrival: {error}");
            continue;
        }
        let arrival = match serde_json::from_slice(&request) {
            Ok(Request::Hook(handoff)) => Arrival::Hook(handoff),
            Ok(Request::Status { status }) => Arrival::Status(status),
            Ok(Request::Locate { locate }) => Arrival::Locate(locate, connection),
            Err(error) => {
                log::error!("unreadable arrival: {error}");
                continue;
            }
        };
        landed.send(arrival).expect("the machine is running");
    }
}

fn acquire(lock: &File) -> bool {
    let deadline = Instant::now() + LOCK_WAIT;
    loop {
        match lock.try_lock() {
            Ok(()) => return true,
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(error)) => panic!("lock: {error}"),
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(LOCK_RETRY);
    }
}

/// What `call` gives once Telegram answers it.
fn answered<T>(call: impl Fn() -> Option<T>) -> T {
    loop {
        match call() {
            Some(answer) => return answer,
            None => std::thread::sleep(RETRY),
        }
    }
}

/// The custom emoji of `RUNNING_ICON`, where one of the chats in `topical` is split into
/// topics and Telegram offers it.
fn running_icon(telegram: &Telegram, topical: &[i64]) -> Option<String> {
    if topical.is_empty() {
        return None;
    }
    let icon = answered(|| telegram.icons())
        .into_iter()
        .find(|sticker| sticker.emoji.as_deref() == Some(RUNNING_ICON))
        .and_then(|sticker| sticker.custom_emoji_id);
    if icon.is_none() {
        log::warn!("Telegram offers no topic icon {RUNNING_ICON}");
    }
    icon
}

/// The bot's main Mini App, which opens the files an answer names, with the `lists` it
/// keeps of them.
fn main_app(bot: &User, lists: Arc<web::Lists>) -> &'static web::App {
    assert!(
        bot.has_main_web_app,
        "web_listen is set, but the bot has no main Mini App"
    );
    let username = bot.username.as_ref().expect("a bot's username");
    Box::leak(Box::new(web::App::new(username, lists)))
}

/// Each command of a menu with the line it is listed under.
type Menu = Vec<(&'static str, &'static str)>;

/// The most commands Telegram takes in one menu, refusing the whole menu beyond.
const MENU_COMMANDS_MAX: usize = 100;

/// The command menus of the user and of each guest. A command running a program is left
/// out where the program is not set, and from a guest's menu with `/exit`, since a guest is
/// refused them.
/// The skills follow in the user's menu alone, since they work with the user's access, as
/// many as the menu has room for.
fn menus(attach: &Program, issues: &Program, skills: &'static [Skill]) -> (Menu, Menu) {
    let mut commands: Vec<_> = COMMANDS
        .iter()
        .copied()
        .filter(|&(command, _)| match command {
            ATTACH => attach.is_set(),
            ISSUES => issues.is_set(),
            _ => true,
        })
        .collect();
    let guests = commands
        .iter()
        .copied()
        .filter(|&(command, _)| ![ATTACH, ISSUES, EXIT].contains(&command))
        .collect();
    let room = MENU_COMMANDS_MAX - commands.len();
    if skills.len() > room {
        log::warn!("the menu leaves out {} skills", skills.len() - room);
    }
    commands.extend(
        skills
            .iter()
            .take(room)
            .map(|skill| (skill.command.as_str(), skill.description.as_str())),
    );
    (commands, guests)
}

/// Reads the chat and queues each update beside the requests, so events from the hooks
/// and messages from the phone are handled in the order they landed. Messages older
/// than this loop are the backlog Telegram still holds, and typing those into a terminal
/// would replay an afternoon of asks.
fn poll(
    telegram: &Telegram,
    landed: &Sender<Arrival>,
    commands: &[(&str, &str)],
    guests: &[(&str, &str)],
    started: i64,
) {
    telegram.register(commands, guests);
    let mut offset = 0;
    loop {
        let Some(updates) = telegram.updates(offset) else {
            std::thread::sleep(RETRY);
            continue;
        };
        for update in updates {
            offset = update.id + 1;
            // A press only redraws a menu or posts an anchor, so a backlog of them
            // replays nothing a terminal would take.
            let arrival = match (update.callback_query, update.message) {
                (Some(press), _) => Arrival::Press(press),
                (None, Some(message)) if message.date >= started => Arrival::Chat(message),
                _ => continue,
            };
            landed.send(arrival).expect("the machine is running");
        }
    }
}

struct Session {
    /// Where the session belongs, which is where it was opened rather than wherever a
    /// turn has since moved.
    dir: PathBuf,
    process: Process,
    pane: Option<Pane>,
    /// The messages of prompts that were submitted while a turn was running. Claude
    /// Code reports such a prompt under the running turn's id and only reveals its own
    /// when that turn begins, so the order they were submitted in is what pairs them.
    queued: VecDeque<Queued>,
    /// What the daemon has typed into this session and not yet seen reported as a
    /// prompt.
    asked: VecDeque<Ask>,
    turn: Option<Turn>,
    /// The turn that finished most recently, so its stragglers do not open it again.
    done: Option<String>,
    /// When its idle time began, in Unix milliseconds: the last event it reported, the
    /// last text the daemon typed into it, or the last time it was found idle and its
    /// window kept open. Typed text counts at once, since the hooks report the prompt only
    /// after it has been submitted.
    idle_since: u64,
    /// Whether its process reported, last, work that runs on between turns: a background
    /// task, such as a subagent, which reports nothing until it finishes, or a scheduled
    /// prompt, which ends with the process.
    background: bool,
    trail: Trail,
    /// The model and the effort its status line last reported, as `Opus 5.5 high`.
    model: Option<String>,
    /// The context its status line last reported, and when, in Unix seconds.
    window: Option<(Window, u64)>,
    transcript: Option<Transcript>,
    /// The program running it, as Claude Code passes it to its hooks in
    /// `CLAUDE_CODE_ENTRYPOINT`: `cli` for the terminal, `claude-vscode` for the editor,
    /// and `sdk-` followed by the interface for the Agent SDK or print mode.
    entrypoint: Option<String>,
    closing: Option<Closing>,
    /// The thread of a compaction that a turn answered for, which the daemon types once the
    /// session is idle.
    compact: Option<Thread>,
    compaction: Option<Compaction>,
}

/// What a `/resume` menu shows of a session and leads back to: the start of its latest
/// prompt, and where it stands in the chat.
#[derive(Serialize, Deserialize, Clone, Default)]
struct Trail {
    prompt: String,
    last: Option<Last>,
    own: Option<Own>,
}

/// A topic opened for one session alone, which no new session inherits, and the place
/// the session stood for in its project when it moved there, which it still counts toward
/// as the place a new session of its project goes.
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Own {
    topic: Place,
    left: Place,
}

/// The last message of a session, its own or one the daemon typed into
/// it, and when it was left. This is how recent a session is everywhere sessions are
/// ordered. A session new to the daemon starts out with no message, where `starting`
/// places it.
#[derive(Serialize, Deserialize, Clone, Copy)]
struct Last {
    place: Place,
    message: Option<i64>,
    /// Unix milliseconds, each later than the one before, so of two events the daemon
    /// handles within a millisecond the later is still the more recent.
    at: u64,
}

/// The `at` of the latest `Last` made.
static LATEST_AT: AtomicU64 = AtomicU64::new(0);

impl Last {
    fn now(place: Place, message: Option<i64>) -> Self {
        let now = now_millis();
        let later = |latest: u64| now.max(latest + 1);
        let latest = LATEST_AT.update(Ordering::Relaxed, Ordering::Relaxed, later);
        Self {
            place,
            message,
            at: later(latest),
        }
    }
}

impl Trail {
    /// Where the session posts between turns, and so where a message replying to
    /// nothing finds it: its project's `chat`, in the topic its last message there went
    /// to, so a session stays in one topic across the turns the terminal starts.
    fn home(&self, chat: i64) -> Place {
        let topic = self
            .last
            .and_then(|last| last.place.topic.filter(|_| last.place.chat == chat));
        Place { chat, topic }
    }

    /// How recent the session is in `place`: one with a message there is ahead of
    /// every one without, and either kind is ordered by when it got there.
    fn recency(&self, place: Place) -> Option<(bool, u64)> {
        self.last
            .filter(|last| last.place == place)
            .map(|last| (last.message.is_some(), last.at))
    }

    /// Where the session stands for its project, and since when: the place of its
    /// last message, or the place it left while it is in a topic of its own.
    fn standing(&self) -> Option<(Place, u64)> {
        let last = self.last?;
        let place = match self.own {
            Some(own) if own.topic == last.place => own.left,
            _ => last.place,
        };
        Some((place, last.at))
    }

    fn at(&self) -> Option<u64> {
        self.last.map(|last| last.at)
    }
}

impl Session {
    fn new(dir: PathBuf, process: Process, pane: Option<Pane>, idle_since: u64) -> Self {
        Self {
            dir,
            process,
            pane,
            queued: VecDeque::new(),
            asked: VecDeque::new(),
            turn: None,
            done: None,
            idle_since,
            background: false,
            trail: Trail::default(),
            model: None,
            window: None,
            transcript: None,
            entrypoint: None,
            closing: None,
            compact: None,
            compaction: None,
        }
    }

    /// A session as the daemon saved it, with its id.
    fn restored(running: Running) -> (String, Self) {
        let Running {
            known,
            process,
            pane,
            idle_since,
            background,
        } = running;
        let mut session = Self::new(known.dir, process, pane, idle_since);
        session.background = background;
        session.trail = known.trail;
        session.transcript = known.transcript.map(Transcript::new);
        session.entrypoint = known.entrypoint;
        (known.id, session)
    }

    /// When its window is next checked for closing, in Unix milliseconds. A session
    /// outside tmux has no window to close.
    fn idle_until(&self, idle: u64) -> Option<u64> {
        (self.turn.is_none() && self.pane.is_some()).then_some(self.idle_since + idle)
    }

    /// Takes in what an event says of the process running it, which may be a new one
    /// after a resume, with none of the work of the one before.
    fn reported(&mut self, process: Process, background: Option<bool>) {
        if self.process != process {
            self.background = false;
        }
        if let Some(background) = background {
            self.background = background;
        }
        self.process = process;
    }

    /// True while closing its window would cut short work it has taken on: a turn, a
    /// compaction running or due, a prompt typed or queued and not yet begun, or work
    /// running on between turns.
    fn busy(&self) -> bool {
        self.turn.is_some()
            || self.compaction.is_some()
            || self.compact.is_some()
            || !self.asked.is_empty()
            || !self.queued.is_empty()
            || self.working_on()
    }

    /// True while it has work running on between turns: a command it started, a
    /// background task, or a scheduled prompt.
    fn working_on(&self) -> bool {
        self.background || tmux::has_children(self.process.pid)
    }

    fn left(&mut self, place: Place, message: Option<i64>) {
        if let Some(message) = message {
            self.trail.last = Some(Last::now(place, Some(message)));
        }
    }

    fn home(&self, telegram: &Telegram) -> Place {
        self.trail.home(telegram.chat(&self.dir))
    }

    /// The Claude Code config directory it runs in.
    fn config(&self) -> Option<&Path> {
        transcript::config_dir(&self.transcript.as_ref()?.path)
    }

    fn transcript_path(&self) -> Option<PathBuf> {
        self.transcript
            .as_ref()
            .map(|transcript| transcript.path.clone())
    }

    fn head(&self, id: &str, prompt: Option<&str>) -> hook::Head {
        hook::Head::new(&self.dir, id, prompt)
    }
}

struct Machine {
    telegram: Arc<Telegram>,
    sessions: BTreeMap<String, Session>,
    opening: Vec<Opening>,
    /// Every exited session, oldest first.
    ended: VecDeque<Known>,
    swept: Instant,
    /// How long a session idles before its window is closed, in milliseconds.
    idle: u64,
    /// Where the running sessions are written.
    running_file: PathBuf,
    /// Where `ended` is written.
    ended_file: PathBuf,
    /// Where the files sent in the chat are saved. A prompt names them, so they are kept
    /// as long as the transcripts that hold it.
    files: PathBuf,
    /// The albums whose messages are still arriving.
    albums: Vec<Album>,
    /// The limits a status line last reported for each Claude Code config directory, and
    /// when, in Unix seconds. Each directory holds a login of its own, which may be to
    /// another account.
    limits: BTreeMap<PathBuf, (Limits, u64)>,
    /// The program `/attach` runs to show a pane on another terminal.
    attach: Program,
    /// The program `/issues` runs to list or file the issues of a project.
    issues: Program,
    /// Whether Claude may create commits and push them for a guest.
    guest_push: bool,
    /// The skills the user's command menu offers.
    skills: &'static [Skill],
    /// The Mini App a file link in an answer opens, which lives as long as the daemon.
    app: Option<&'static web::App>,
    /// The chats split into topics, where a project's sessions post in a topic of their
    /// own.
    topical: Vec<i64>,
    /// The custom emoji of `RUNNING_ICON`, where a chat is split into topics and Telegram
    /// offers it.
    icon: Option<String>,
    /// The topics showing `RUNNING_ICON` as far as the daemon set it, as `(chat, topic)`.
    /// Telegram does not tell which icon a topic shows, so this is the daemon's own record.
    shown: BTreeSet<(i64, i64)>,
    /// Where `shown` is written.
    icons_file: PathBuf,
    /// The topics where a running session stood at the last `mark`.
    lit: BTreeSet<(i64, i64)>,
}

/// A session the daemon has heard from: where it ran, which is where a reply to it
/// resumes it once it has exited, and its trail.
#[derive(Serialize, Deserialize, Clone)]
struct Known {
    id: String,
    dir: PathBuf,
    trail: Trail,
    /// The transcript its hooks named, which only a running session reports.
    #[serde(default)]
    transcript: Option<PathBuf>,
    #[serde(default)]
    entrypoint: Option<String>,
}

/// A running session, with the process and the pane a message from the chat is typed
/// into. What the daemon saves of it outlives a restart of the daemon or the machine, so
/// a session idle through one is still reachable, or resumed once its process is gone,
/// while a turn in flight and what the chat asked of a window are left behind.
#[derive(Serialize, Deserialize)]
struct Running {
    #[serde(flatten)]
    known: Known,
    #[serde(flatten)]
    process: Process,
    pane: Option<Pane>,
    /// Unix milliseconds.
    idle_since: u64,
    #[serde(default)]
    background: bool,
}

/// A file not written yet holds nothing. One that does not parse stops the daemon, since
/// its next save would overwrite the record.
fn load<T: DeserializeOwned + Default>(path: &Path) -> T {
    let parsed = match fs::read(path) {
        Ok(raw) => serde_json::from_slice(&raw),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(error) => Err(serde_json::Error::io(error)),
    };
    parsed.unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// Renamed into place, so a daemon killed mid-write leaves the last version whole.
fn store(path: &Path, value: &impl Serialize) {
    let written = path.with_extension("tmp");
    let raw = serde_json::to_vec(value).expect("the state serializes");
    if let Err(error) = fs::write(&written, raw).and_then(|()| fs::rename(&written, path)) {
        log::error!("save {}: {error}", path.display());
    }
}

/// The time now in Unix milliseconds.
pub fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).expect("a date before 2^64 ms")
        })
}

/// What the chat asked, waiting for the session of the window the daemon opened for it.
struct Opening {
    dir: PathBuf,
    /// What the window runs. The ask waits for the session the window resumes, for the
    /// next session to start in the window's pane where it runs a branch, and for the
    /// next session to start in `dir` where it runs a new one.
    start: Start,
    pane: Pane,
    ask: Awaiting,
    /// When the chat is shown the window, unless its session has started by then.
    stalls: Option<Instant>,
}

/// The messages of an album that have arrived, which wait until `due` for the next.
struct Album {
    group: String,
    parts: Vec<Message>,
    due: Instant,
}

/// What a window the daemon opened was asked for.
enum Awaiting {
    /// A prompt to type once the session is ready.
    Prompt(Ask),
    /// The window alone, shown on another terminal by `/attach` asked in this place.
    Terminal(Place),
    /// A branch, which `/branch` asked for in this thread.
    Branch(Thread),
}

impl Awaiting {
    fn place(&self) -> Place {
        match self {
            Self::Prompt(ask) => ask.place,
            Self::Terminal(place) => *place,
            Self::Branch(thread) => thread.place,
        }
    }

    /// The message that asked, which a word about the window replies to.
    fn message(&self) -> Option<i64> {
        match self {
            Self::Prompt(ask) => Some(ask.message),
            Self::Terminal(_) => None,
            Self::Branch(thread) => thread.prompt,
        }
    }
}

impl Machine {
    fn arrival(&mut self, arrival: Arrival) {
        match arrival {
            Arrival::Hook(handoff) => {
                self.hook(
                    handoff.process,
                    handoff.transcribed,
                    handoff.pane(),
                    handoff.entrypoint,
                    &handoff.event,
                );
            }
            Arrival::Status(status) => self.status(status),
            Arrival::Locate(question, mut asker) => {
                let placement = self.locate(question.session.as_deref(), &question.cwd);
                let answer = serde_json::to_vec(&placement).expect("a placement serializes");
                if let Err(error) = asker.write_all(&answer) {
                    log::warn!("answer {}: {error}", question.cwd.display());
                }
            }
            Arrival::Press(press) => self.press(&press),
            Arrival::Chat(message) => self.arrived(message),
            Arrival::Page(asked) => self.page(asked),
        }
    }

    /// A message from the chat, which waits for the rest of its album where it is part
    /// of one.
    fn arrived(&mut self, message: Message) {
        let Some(group) = message.media_group_id.clone() else {
            return self.chat(&[message]);
        };
        let due = Instant::now() + ALBUM_WAIT;
        match self.albums.iter_mut().find(|album| album.group == group) {
            Some(album) => {
                album.parts.push(message);
                album.due = due;
            }
            None => self.albums.push(Album {
                group,
                parts: vec![message],
                due,
            }),
        }
    }

    fn hook(
        &mut self,
        process: Process,
        transcribed: bool,
        pane: Option<Pane>,
        entrypoint: Option<String>,
        event: &Event,
    ) {
        let id = event.session_id.clone();
        // An ending changes nothing the session is remembered by, and a session the
        // daemon never heard from before its end has nothing to remember.
        // A process going on with another session ends the current one ahead of the next
        // one's start, which still needs it in the pane to tell a branch's origin, so that
        // start ends it.
        if event.hook_event_name == "SessionEnd" {
            if !event.switched() && self.sessions.contains_key(&id) {
                self.end(&id);
                self.save();
            }
            return;
        }
        let directory = event.directory();
        if !self.sessions.contains_key(&id) {
            let dir = directory
                .clone()
                .unwrap_or_else(|| PathBuf::from(&event.cwd));
            let mut session = Session::new(dir, process, pane.clone(), now_millis());
            // A resumed session keeps its id, and with its trail its topic. A stray one
            // moves as a new session would, unless the chat resumed it, which placed it
            // where it was asked.
            if let Some(index) = self.ended.iter().position(|ended| ended.id == id) {
                session.trail = self.ended.remove(index).expect("a listed index").trail;
                self.save_ended();
                let asked = self.opening.iter().any(
                    |opening| matches!(&opening.start, Start::Resume(resumed) if *resumed == id),
                );
                if self.strays(&session) && !asked {
                    session.trail.last = Some(Last::now(self.starting(&session.dir), None));
                }
            } else {
                // A session opened from the chat belongs where it was asked for.
                let opening = self
                    .waiting(&id, &session.dir, session.pane.as_ref())
                    .first()
                    .map(|&index| &self.opening[index]);
                let origin = match opening.map(|opening| &opening.start) {
                    Some(Start::Fork { origin, .. }) => Some(origin.as_str()),
                    _ if event.source.as_deref() == Some("fork") => {
                        self.branched_from(&id, session.pane.as_ref())
                    }
                    _ => None,
                };
                // A branch carries its conversation over, latest prompt and place included.
                let origin = origin.and_then(|origin| {
                    self.known()
                        .find(|(id, _, _)| *id == origin)
                        .map(|(_, _, trail)| trail)
                });
                if let Some(trail) = origin {
                    session.trail.prompt.clone_from(&trail.prompt);
                }
                let asked = opening.map(|opening| opening.ask.place());
                let place = asked
                    .or_else(|| origin?.last.map(|last| last.place))
                    .unwrap_or_else(|| self.starting(&session.dir));
                session.trail.last = Some(Last::now(place, None));
            }
            self.sessions.insert(id.clone(), session);
        }
        let session = self.sessions.get_mut(&id).expect("a session just listed");
        session.reported(process, event.background());
        session.pane = pane;
        session.entrypoint = entrypoint;
        session.idle_since = now_millis();
        if let Some(directory) = directory {
            session.dir = directory;
        }
        if let Some(path) = &event.transcript_path
            && session
                .transcript
                .as_ref()
                .is_none_or(|transcript| transcript.path != Path::new(path))
            && transcribed
        {
            session.transcript = Some(Transcript::new(PathBuf::from(path)));
        }

        // Claude Code reports none of these while it compacts, so a compaction still
        // running ended without a summary, such as one cancelled in the terminal.
        if matches!(
            event.hook_event_name.as_str(),
            "UserPromptSubmit" | "PreToolUse" | "Stop" | "StopFailure" | "PreCompact"
        ) {
            self.uncompacted(&id, "Ended without a summary");
        }
        match event.hook_event_name.as_str() {
            "SessionStart" => {
                if event.source.as_deref() == Some("fork") {
                    self.branched(&id, event.session_title.as_deref());
                }
                self.started(&id);
                self.replaced(&id);
            }
            "UserPromptSubmit" => self.submitted(&id, event),
            "MessageDisplay" => self.delta(&id, event),
            "PreToolUse" => self.calling(&id, event),
            "PostToolUse" | "PostToolUseFailure" => self.called(&id, event),
            "Stop" | "StopFailure" => self.finish(&id, event),
            "PreCompact" => self.compacting(&id, event),
            "PostCompact" => self.compacted(&id, event),
            // A session waiting on a dialog is the other thing worth coming back to.
            "Notification" if event.dialog() => self.asking(&id, event),
            "Notification" => self.aside(&id, event, Sound::Ring),
            _ => self.aside(&id, event, Sound::Silent),
        }
        self.dialog(&id, event.dialog());
        // Streamed text and tool calls arrive many times a second and change nothing
        // saved but `idle_since` and the trail, which the next event at a turn's edges
        // saves.
        if !matches!(
            event.hook_event_name.as_str(),
            "MessageDisplay" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
        ) {
            self.save();
        }
    }

    fn save(&self) {
        let running: Vec<_> = self
            .sessions
            .iter()
            .map(|(id, session)| Running {
                known: Known {
                    id: id.clone(),
                    dir: session.dir.clone(),
                    trail: session.trail.clone(),
                    transcript: session.transcript_path(),
                    entrypoint: session.entrypoint.clone(),
                },
                process: session.process,
                pane: session.pane.clone(),
                idle_since: session.idle_since,
                background: session.background,
            })
            .collect();
        store(&self.running_file, &running);
    }

    /// Written only when `ended` changes, since it is on disk and far larger than the
    /// running sessions.
    fn save_ended(&self) {
        store(&self.ended_file, &self.ended);
    }

    /// Where a file the session asks to show goes: the thread of its turn, below
    /// everything the turn has said so far, under the head a message of the turn carries,
    /// so a reply to the file reaches the session. A file sent from outside any session
    /// goes bare to where the most recent session of the directory it was sent from
    /// stands, or else outside every topic of the directory's chat.
    fn locate(&mut self, id: Option<&str>, cwd: &Path) -> Result<Placement, String> {
        let Some(id) = id else {
            return Ok(Placement {
                place: self.inherited(cwd).unwrap_or(Place {
                    chat: self.telegram.chat(cwd),
                    topic: None,
                }),
                reply_to: None,
                caption: None,
            });
        };
        if !self.sessions.contains_key(id) {
            return Err(format!("session {id} has not reported to klaudo"));
        }
        self.seal(id);
        let session = &self.sessions[id];
        let turn = session.turn.as_ref();
        let head = session.head(id, turn.map(|turn| turn.prompt_id.as_str()));
        let took = turn.map_or_default(|turn| took(turn.started.elapsed()));
        let caption = format!("{}{took}", head.html());
        let thread = self.thread(session);
        Ok(Placement {
            place: thread.place,
            reply_to: thread.prompt,
            caption: Some(caption),
        })
    }

    /// Whether the session's home lies where no new session of its project starts:
    /// outside every topic of a chat split into topics, or in another chat than its
    /// project's.
    fn strays(&self, session: &Session) -> bool {
        let home = session.home(&self.telegram);
        (home.topic.is_none() && self.topical.contains(&home.chat)) || self.exiled(session)
    }

    /// Whether the session last stood in another chat than its project's, which only a
    /// change to the config between two runs of the daemon leaves it in.
    fn exiled(&self, session: &Session) -> bool {
        session
            .trail
            .last
            .is_some_and(|last| last.place.chat != self.telegram.chat(&session.dir))
    }

    /// Moves each running session left in another chat than its project's to where a
    /// new session of its project starts.
    fn rehome(&mut self) {
        let moved: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| self.exiled(session))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &moved {
            let place = self.starting(&self.sessions[id].dir);
            let session = self.sessions.get_mut(id).expect("a session just listed");
            session.trail.last = Some(Last::now(place, None));
        }
        if !moved.is_empty() {
            self.save();
        }
    }

    /// Where a session's messages go: its turn's thread, or its home between turns.
    fn thread(&self, session: &Session) -> Thread {
        session.turn.as_ref().map_or(
            Thread {
                place: session.home(&self.telegram),
                prompt: None,
            },
            |turn| turn.thread,
        )
    }

    /// The next moment `tick` has work: a tool call settling, a message falling due, a
    /// turn due to show its session typing or sent Escape and not seen stopping, an answer
    /// waiting for its transcript, a compaction watched for its end, a session idle long
    /// enough to close, or the sweep for a session killed mid-turn or a window closed
    /// before its session started, a window whose session is late to start, or text typed
    /// as a prompt that Claude Code is late to report. With none, only an arrival wakes it.
    fn due(&self) -> Option<Instant> {
        let now = now_millis();
        let idle = self.sessions.values().filter_map(|session| {
            let at = session.idle_until(self.idle)?;
            Some(Instant::now() + Duration::from_millis(at.saturating_sub(now)))
        });
        let turns = || {
            self.sessions.iter().filter_map(|(id, session)| {
                let turn = session.turn.as_ref()?;
                Some((Links::new(self.app, id, turn.since()), turn))
            })
        };
        let sweep =
            (turns().next().is_some() || !self.opening.is_empty()).then(|| self.swept + SWEEP);
        turns()
            .flat_map(|(links, turn)| {
                [
                    turn.follow_due(),
                    turn.due(links.as_ref()),
                    (!turn.dialog).then_some(turn.typing),
                    turn.stop_due(),
                ]
            })
            .flatten()
            .chain(sweep)
            .chain(idle)
            .chain(
                self.sessions
                    .values()
                    .filter_map(|session| session.closing.as_ref())
                    .map(|_| Instant::now() + POLL),
            )
            .chain(
                self.sessions
                    .values()
                    .filter_map(|session| session.compaction.as_ref())
                    .map(Compaction::due),
            )
            .chain(self.albums.iter().map(|album| album.due))
            .chain(self.opening.iter().filter_map(|opening| opening.stalls))
            .chain(
                self.sessions
                    .values()
                    .flat_map(|session| session.asked.iter().filter_map(|ask| ask.stalls))
                    .map(Stall::at),
            )
            .min()
    }

    fn tick(&mut self) {
        if self.swept.elapsed() >= SWEEP {
            self.sweep();
        }
        self.stalled();
        let now = Instant::now();
        let (complete, arriving): (Vec<_>, _) = std::mem::take(&mut self.albums)
            .into_iter()
            .partition(|album| album.due <= now);
        self.albums = arriving;
        for album in complete {
            self.chat(&album.parts);
        }
        let ids: Vec<String> = self.sessions.keys().cloned().collect();
        for id in ids {
            self.close(&id, false);
            self.stopped(&id);
            self.compaction_over(&id);
            self.follow(&id);
            self.show(&id);
            self.keep_typing(&id);
        }
        self.close_idle();
    }

    /// Closes the window of every session idle long enough, which ends it as the sweep
    /// finds its process gone. A window the user opened is never closed.
    fn close_idle(&mut self) {
        let now = now_millis();
        for (id, session) in &mut self.sessions {
            if session.idle_until(self.idle).is_none_or(|at| at > now) {
                continue;
            }
            session.idle_since = now;
            let pane = session.pane.as_ref().expect("a session with a window");
            if pane.owned()
                && !session.working_on()
                && let Err(error) = pane.close()
            {
                log::warn!("close {id}: {error}");
            }
        }
    }

    /// Shows the chat the screen of each window whose session is late to start, and of
    /// each session late to take in typed text, once, with a button that attaches to it
    /// where `attach_command` is set. Unreported text that the input box no longer holds
    /// by then is marked taken in instead. Enter is pressed again first for text still in the input box,
    /// which a dialog would take as its default choice instead.
    fn stalled(&mut self) {
        let now = Instant::now();
        for opening in &mut self.opening {
            if opening.stalls.is_none_or(|at| at > now) {
                continue;
            }
            opening.stalls = None;
            // The sweep reports a window whose command exited, with the same screen.
            if opening.pane.dead() {
                continue;
            }
            let text = format!(
                "the window opened in {} has not started its session{}",
                code(&tilde(&opening.dir)),
                chat::fenced(&opening.pane)
            );
            self.telegram.buttoned(
                opening.ask.place(),
                &text,
                Sound::Silent,
                opening.ask.message(),
                &attach::button(&self.attach, &opening.pane),
            );
        }
        for (id, session) in &mut self.sessions {
            let dialog = session.turn.as_ref().is_some_and(|turn| turn.dialog);
            for ask in &mut session.asked {
                let Some(stall) = ask.stalls.filter(|stall| stall.at() <= now) else {
                    continue;
                };
                ask.stalls = None;
                // The session may have been resumed outside tmux since it was typed into.
                let Some(pane) = &session.pane else {
                    continue;
                };
                if ask.unreported && !pane.keeps(&ask.text) {
                    self.telegram.acknowledge(ask.place.chat, ask.message);
                    continue;
                }
                if let Stall::Enter(at) = stall {
                    ask.stalls = Some(Stall::Show(at + STALL.saturating_sub(ENTER_AGAIN)));
                    if !dialog && pane.drafts(&ask.text) {
                        match pane.enter() {
                            Ok(()) => log::info!(
                                "{id}: Enter pressed again for message {} of {} characters",
                                ask.message,
                                ask.text.chars().count()
                            ),
                            Err(error) => log::warn!("{id}: tmux: {error}"),
                        }
                    }
                    continue;
                }
                let text = format!(
                    "Claude Code has not taken this in within {}s{}",
                    STALL.as_secs(),
                    chat::fenced(pane)
                );
                self.telegram.buttoned(
                    ask.place,
                    &text,
                    Sound::Silent,
                    Some(ask.message),
                    &attach::button(&self.attach, pane),
                );
            }
        }
    }

    fn sweep(&mut self) {
        self.swept = Instant::now();
        let exited: Vec<Opening> = self
            .opening
            .extract_if(.., |opening| !opening.pane.open() || opening.pane.dead())
            .collect();
        // The asks resuming one session share its window, so every report takes the
        // screen before any window closes.
        let reports: Vec<String> = exited
            .iter()
            .map(|opening| {
                format!(
                    "Claude Code exited in {}, so this message reached no session{}",
                    code(&tilde(&opening.dir)),
                    chat::fenced(&opening.pane)
                )
            })
            .collect();
        let mut kept: Vec<&Pane> = Vec::new();
        for (opening, text) in exited.iter().zip(&reports) {
            let sent = self.telegram.send(
                opening.ask.place(),
                text,
                Sound::Silent,
                opening.ask.message(),
            );
            // A report that failed leaves the screen in tmux as its only copy.
            if sent.is_none() {
                kept.push(&opening.pane);
            }
        }
        let mut closed: Vec<&Pane> = Vec::new();
        for pane in exited.iter().map(|opening| &opening.pane) {
            if kept.contains(&pane) || closed.contains(&pane) || !pane.open() {
                continue;
            }
            closed.push(pane);
            if let Err(error) = pane.close() {
                log::warn!("tmux: {error}");
            }
        }
        let gone: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| !session.process.running())
            .map(|(id, _)| id.clone())
            .collect();
        if gone.is_empty() {
            return;
        }
        for id in gone {
            self.end(&id);
        }
        self.save();
    }

    /// A session that ended mid-turn never sends Stop, and what it did say still goes.
    /// Its process may linger after `SessionEnd`, or it may have been killed before
    /// saying anything, so both that event and the sweep end a session here.
    fn end(&mut self, id: &str) {
        self.close(id, true);
        self.uncompacted(id, "Ended without a summary");
        self.seal(id);
        let live = self
            .sessions
            .get_mut(id)
            .and_then(|session| session.turn.as_mut())
            .and_then(|turn| Some((turn.thread.place.chat, turn.live.take()?)));
        if let Some((chat, message)) = live {
            self.telegram.delete(chat, message);
        }
        let session = self.sessions.remove(id).expect("a session that ended");
        self.exited(Known {
            id: id.to_owned(),
            transcript: session.transcript_path(),
            entrypoint: session.entrypoint,
            dir: session.dir,
            trail: session.trail,
        });
    }

    /// Ends every other session of the pane session `id` started in, since a pane runs
    /// one session at a time.
    fn replaced(&mut self, id: &str) {
        let pane = self.sessions[id].pane.clone();
        let left: Vec<String> = self
            .sessions
            .iter()
            .filter(|(other, session)| *other != id && pane.is_some() && session.pane == pane)
            .map(|(other, _)| other.clone())
            .collect();
        if left.is_empty() {
            return;
        }
        for other in left {
            self.end(&other);
        }
        self.save();
    }

    /// Remembers a session that is not running, which a reply resumes.
    fn exited(&mut self, known: Known) {
        self.ended.push_back(known);
        if self.ended.len() > ENDED_MAX
            && let Some(forgotten) = self.ended.pop_front()
            && let Some(app) = self.app
        {
            app.lists().forget(&forgotten.id);
        }
        self.save_ended();
    }

    /// The topic of a chat split into topics where a session with `trail` in `dir`
    /// stands between turns, as `(chat, topic)`.
    fn topic(&self, trail: &Trail, dir: &Path) -> Option<(i64, i64)> {
        let home = trail.home(self.telegram.chat(dir));
        Some((home.chat, home.topic?)).filter(|(chat, _)| self.topical.contains(chat))
    }

    /// The topics of the chats split into topics where a running session stands between
    /// turns.
    fn running_topics(&self) -> BTreeSet<(i64, i64)> {
        self.sessions
            .values()
            .filter_map(|session| self.topic(&session.trail, &session.dir))
            .collect()
    }

    /// Gives the topics the icon they should show once the topics where a session runs
    /// change, each topic whose running sessions came or went and each that Telegram
    /// failed to change before.
    fn mark(&mut self) {
        let lit = self.running_topics();
        if lit != self.lit {
            self.lit = lit;
            self.paint(&self.lit ^ &self.shown);
        }
    }

    /// Gives each of `topics` the icon it should show: `RUNNING_ICON` while a session runs
    /// there, and the default otherwise.
    fn paint(&mut self, topics: BTreeSet<(i64, i64)>) {
        let Some(icon) = self.icon.clone() else {
            return;
        };
        let before = self.shown.clone();
        for topic in topics {
            let running = self.lit.contains(&topic);
            let shows = if running { icon.as_str() } else { "" };
            if self.telegram.mark(topic.0, topic.1, shows) {
                if running {
                    self.shown.insert(topic);
                } else {
                    self.shown.remove(&topic);
                }
            }
        }
        if self.shown != before {
            store(&self.icons_file, &self.shown);
        }
    }

    fn say(&self, place: Place, text: &str) {
        self.telegram.send(place, text, Sound::Silent, None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_takes_as_many_skills_as_telegram_lists() {
        let skills: Vec<_> = (0..MENU_COMMANDS_MAX)
            .map(|index| Skill {
                name: format!("s{index}"),
                command: format!("s{index}"),
                description: String::new(),
                compacts: false,
            })
            .collect();
        let none = Program::new("attach_command", None);
        let (commands, _) = menus(&none, &none, skills.leak());
        assert_eq!(commands.len(), MENU_COMMANDS_MAX);
        assert_eq!(commands[0].0, chat::NEW);
    }

    #[test]
    fn a_later_last_is_more_recent_within_a_millisecond() {
        let place = Place {
            chat: 1,
            topic: None,
        };
        let ats: Vec<u64> = (0..1000).map(|_| Last::now(place, None).at).collect();
        assert!(ats.is_sorted_by(|earlier, later| earlier < later));
    }
}
