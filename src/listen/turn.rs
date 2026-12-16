//! A turn, from the prompt that starts it to the answer that closes it, as the
//! messages the chat shows of it.

use std::collections::{BTreeMap, VecDeque};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::changes::{self, Start, Summary};
use crate::hook::{self, Event, Produced, Tool};
use telegrafo::Message;

use crate::telegram::{self, Admitted, Guest, MAX_BLOCKS, MAX_BYTES, Place, Post, Sound};
use crate::web::Links;

use super::attach;
use super::chat::{NEW, fenced, unreminded};
use super::render::{Call, Outcome, RESULT_MAX, SUMMARY_MAX, first_line, listing, took};
use super::transcript::{self, Block, Transcript};
use super::usage::status_line;
use super::{Machine, Session};

/// The longest the message showing an open segment goes without its clock advancing,
/// so a turn that goes quiet inside a long tool call still reads as running.
const REFRESH: Duration = Duration::from_secs(30);
/// The shortest gap between two rewrites of that message. It is also how long a turn
/// runs before the message exists, so a turn answered at once leaves nothing to take
/// back.
const REWRITE: Duration = Duration::from_secs(3);
/// The shortest gap between two rewrites in a group. Telegram lets a bot send a group 20
/// messages a minute and counts a rewrite as one, so this leaves room for the rest of the
/// turn and for other sessions posting there.
const GROUP_REWRITE: Duration = Duration::from_secs(10);
/// How often a running turn shows its session typing, within the five seconds Telegram
/// shows a chat action for.
const TYPING: Duration = Duration::from_secs(4);
/// How long an open segment's text stays quiet before the message showing it is
/// rewritten, so a `Stop` arriving milliseconds behind its answer takes over and the
/// answer does not stand in the chat twice.
const SETTLE: Duration = Duration::from_millis(100);
/// What `/stop` or `/background` reaching a session without a running turn is answered
/// with.
const NOTHING_RUNS: &str = "no turn is running in that conversation";
/// How long a turn sent Escape has to show up interrupted in its transcript before the
/// chat hears that it did not stop.
const STOP_WAIT: Duration = Duration::from_secs(5);
/// How long the answer closing a turn waits for the transcript to record the turn's end,
/// since Claude Code writes the turn's last call only along with it, after the Stop hooks
/// have run. The figures under the answer leave that call out otherwise.
const CLOSE_WAIT: Duration = Duration::from_secs(2);
/// How often a transcript is read while a turn waits on it, for a record of up to tens
/// of milliseconds.
pub(super) const POLL: Duration = Duration::from_millis(50);
/// How often a compaction's transcript is read for a failure while nobody waits for the
/// compaction to stop.
const COMPACTION_POLL: Duration = Duration::from_secs(1);
/// What a compaction's notice says while it runs.
const COMPACTING: &str = "Compacting the conversation…";
/// What Claude Code appends to the transcript as a user message when a turn is
/// interrupted, ending in ` for tool use]` when it cut a tool call short. No hook reports
/// an interruption, and the text is Claude Code's internal format.
const INTERRUPTED: &str = "[Request interrupted by user";

/// The status words Claude Code cycles through while a turn is running.
const WORDS: &[&str] = &[
    "Baking",
    "Booping",
    "Brewing",
    "Churning",
    "Cogitating",
    "Computing",
    "Conjuring",
    "Considering",
    "Cooking",
    "Crafting",
    "Deliberating",
    "Determining",
    "Forging",
    "Herding",
    "Honking",
    "Hustling",
    "Ideating",
    "Inferring",
    "Marinating",
    "Moseying",
    "Mulling",
    "Musing",
    "Noodling",
    "Percolating",
    "Pondering",
    "Processing",
    "Puttering",
    "Reticulating",
    "Ruminating",
    "Schlepping",
    "Shucking",
    "Simmering",
    "Spinning",
    "Stewing",
    "Synthesizing",
    "Thinking",
    "Vibing",
];

/// What a message carries around a segment's text, its title and status line, in bytes
/// and blocks with room to spare.
const FRAME: usize = 1024;
const FRAME_BLOCKS: usize = 4;
/// How much of a session's latest prompt its button in a `/resume` menu shows.
const PROMPT_MAX: usize = 40;

/// One stretch of a turn: an assistant message and the run of tool calls it goes on to
/// make. It is written into the turn's open message until the next one starts and that
/// message is its own. A turn opens with an empty segment, so what stands in the chat
/// while nothing has been said is the status line.
struct Segment {
    calls: Vec<Call>,
    said: Option<Words>,
    /// What the open message was last written with and when, absent until it exists.
    written: Option<(String, Instant)>,
    /// The message this segment finished in, which is what an outcome arriving later
    /// rewrites.
    posted: Option<Posted>,
    /// When the segment last received text.
    heard: Instant,
}

/// The words a segment opens with. The hooks stream an assistant message's text as it is
/// written, and the transcript records it whole along with the narration and tool calls
/// of each message, in the order the terminal shows them, which is the order the chat
/// follows. A hook's message id is its own, so a transcript's text is paired with the
/// deltas it holds.
enum Words {
    /// The deltas of hook message `stream` by index, because three hook processes run at
    /// once and one can arrive ahead of its predecessor.
    Streamed {
        stream: String,
        chunks: BTreeMap<u32, String>,
    },
    /// The text the transcript recorded, which later deltas leave as it is. The stream is
    /// absent while the transcript has recorded text whose first delta has not arrived.
    Recorded {
        stream: Option<String>,
        text: String,
    },
    /// What the terminal shows above the tool calls of a message, which no hook reports.
    Narration(String),
}

impl Words {
    fn text(&self) -> String {
        match self {
            Self::Streamed { chunks, .. } => chunks.values().map(String::as_str).collect(),
            Self::Recorded { text, .. } | Self::Narration(text) => text.clone(),
        }
    }

    fn stream(&self) -> Option<&str> {
        match self {
            Self::Streamed { stream, .. } => Some(stream),
            Self::Recorded { stream, .. } => stream.as_deref(),
            Self::Narration(_) => None,
        }
    }

    /// Whether these are deltas that the transcript's `text` records.
    fn recorded_as(&self, text: &str) -> bool {
        matches!(self, Self::Streamed { chunks, .. }
            if chunks.values().all(|chunk| text.contains(chunk.as_str())))
    }
}

/// What the hooks reported ahead of the transcript, in the order they reported it, which
/// joins the chat once the transcript has recorded every call announced and the words
/// streaming before it. What still waits when the turn ends joins in this order.
enum Waiting {
    Words(Words),
    /// A tool call of the main conversation, which takes its place in the turn once the
    /// transcript records it.
    Announced(Call),
    /// A subagent's tool call, which its own transcript records.
    Call(Call),
}

/// A message a segment finished in.
#[derive(Clone, Copy)]
struct Posted {
    /// The turn may have moved to another chat since.
    chat: i64,
    message: i64,
    /// The elapsed time stamped on it.
    elapsed: Duration,
    /// A markdown file, which a rewrite replaces whole.
    filed: bool,
}

impl Segment {
    fn new() -> Self {
        Self {
            calls: Vec::new(),
            said: None,
            written: None,
            posted: None,
            heard: Instant::now(),
        }
    }

    fn saying(words: Words) -> Self {
        Self {
            said: Some(words),
            ..Self::new()
        }
    }

    /// True for the tool call `id`.
    fn holds(&self, id: &str) -> bool {
        self.calls.iter().any(|call| call.id == id)
    }

    /// The words, then the run they introduce, with the calls a reader follows in view
    /// while the segment is `live`.
    fn text(&self, live: bool, links: Option<&Links>) -> String {
        let words = telegram::rich_markdown(&self.said.as_ref().map_or_default(Words::text), links);
        match (words.as_str(), self.calls.as_slice()) {
            (_, []) => words,
            ("", calls) => listing(calls, live),
            (_, calls) => format!("{words}\n\n{}", listing(calls, live)),
        }
    }
}

/// The place a turn is posted in and the message there carrying what was asked, which
/// the rest of the turn replies to. A turn asked from the phone stays in the place it was
/// asked in, and any other goes to the session's home.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Thread {
    pub(super) place: Place,
    pub(super) prompt: Option<i64>,
}

/// The answer that closes a turn, waiting for the transcript to record the turn's end.
pub(super) struct Closing {
    answer: Post,
    thread: Thread,
    /// The message showing the turn running, which the answer replaces.
    live: Option<i64>,
    until: Instant,
}

/// Text from the chat and the message that carried it, which is the thread the turn it
/// becomes replies into.
pub(super) struct Ask {
    pub(super) text: String,
    /// The files sent with the text, saved on this machine.
    pub(super) files: Vec<PathBuf>,
    pub(super) place: Place,
    pub(super) message: i64,
    /// The guest who sent the text, which is `None` for the user.
    pub(super) guest: Option<Guest>,
    /// What the daemon does next unless Claude Code has taken the text in by then.
    pub(super) stalls: Option<Stall>,
    /// Whether Claude Code takes the text in without reporting a prompt, as a command of
    /// its own or a shell command, which it has done once its input box no longer holds
    /// the text.
    pub(super) unreported: bool,
    /// Whether the daemon types `/compact` once the turn of the text ends with an answer.
    pub(super) compacts: bool,
}

/// A step the daemon takes for typed text that Claude Code has yet to take in, and when.
#[derive(Clone, Copy)]
pub(super) enum Stall {
    /// Press Enter again if the input box still holds the text.
    Enter(Instant),
    /// Show the chat the terminal.
    Show(Instant),
}

impl Stall {
    pub(super) fn at(self) -> Instant {
        match self {
            Self::Enter(at) | Self::Show(at) => at,
        }
    }
}

impl Ask {
    /// The thread the answer to the text replies into: the message that carried it.
    pub(super) fn thread(&self) -> Thread {
        Thread {
            place: self.place,
            prompt: Some(self.message),
        }
    }

    /// The text followed by a line per file. Claude Code turns a paste that is one
    /// image's path alone into an attachment, which leaves the prompt it reports
    /// unlike the text typed, so each path goes in a code span.
    pub(super) fn prompt(&self) -> String {
        let paths = self
            .files
            .iter()
            .map(|path| format!("`{}`", path.display()));
        std::iter::once(self.text.clone())
            .filter(|text| !text.is_empty())
            .chain(paths)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// A prompt submitted while a turn was running, waiting for the turn that takes it in.
pub(super) struct Queued {
    thread: Thread,
    /// Whether the daemon types `/compact` once that turn ends with an answer.
    compacts: bool,
    prompt: String,
}

/// One turn, from the event that started it to its Stop.
pub(super) struct Turn {
    pub(super) prompt_id: String,
    /// Where this turn starts in the list of status words.
    seed: u64,
    pub(super) started: Instant,
    pub(super) thread: Thread,
    compacts: bool,
    /// The message at the foot of the turn, carrying the open segment and the status
    /// line. The segment that finishes in it takes it, and the next one opens another.
    pub(super) live: Option<i64>,
    segment: Option<Segment>,
    /// The segments the chat already has, kept because what belongs in one goes on
    /// arriving after it was posted.
    sealed: Vec<Segment>,
    waiting: VecDeque<Waiting>,
    /// When the chat is next shown the session typing, unless it waits on a dialog.
    pub(super) typing: Instant,
    /// Whether the session waits on a dialog, which the Enter after a reply would answer
    /// with its default choice.
    pub(super) dialog: bool,
    stopping: Option<Stopping>,
    /// Where the turn started in the session's working tree, `None` outside one.
    start: Option<Start>,
}

/// A compaction running in a session, from its `PreCompact` until it ends.
pub(super) struct Compaction {
    /// The thread the notice and the summary stand in.
    thread: Thread,
    /// The turn it started in, which the heads of its messages name.
    prompt: Option<String>,
    /// The message saying it is running, absent when Telegram refused it.
    notice: Option<i64>,
    /// How far the transcript is read for a failure.
    read: u64,
    /// The transcript entry of the `/compact` that started it, which a failure follows.
    command: Option<String>,
    /// Until when the input box is watched for the `/compact` that Escape puts back.
    stopping: Option<Instant>,
}

impl Compaction {
    /// When the transcript or the input box is next read.
    pub(super) fn due(&self) -> Instant {
        Instant::now() + self.stopping.map_or(COMPACTION_POLL, |_| POLL)
    }
}

/// Escape sent to a turn's pane, until its transcript shows the turn interrupted.
struct Stopping {
    /// How long the transcript was then, so an earlier interruption is left out.
    from: u64,
    until: Instant,
}

impl Turn {
    /// The commit the turn started from, which the files its answers link to show their
    /// changes since.
    pub(super) fn since(&self) -> Option<String> {
        self.start.as_ref().map(|start| start.head.clone())
    }

    fn new(prompt_id: String, queued: &Queued, dir: &Path) -> Self {
        Self {
            start: changes::start(dir),
            segment: Some(Segment::new()),
            seed: seed(&prompt_id),
            prompt_id,
            started: Instant::now(),
            thread: queued.thread,
            compacts: queued.compacts,
            live: None,
            sealed: Vec::new(),
            waiting: VecDeque::new(),
            typing: Instant::now(),
            dialog: false,
            stopping: None,
        }
    }

    /// Goes on in `thread`, leaving what it posted where it is. The message showing the
    /// open segment is posted again there, so the one it was in, as `(chat, message)`,
    /// is for the caller to take back.
    pub(super) fn relocate(&mut self, thread: Thread) -> Option<(i64, i64)> {
        let left = self.live.take().map(|live| (self.thread.place.chat, live));
        self.thread = thread;
        if let Some(segment) = self.segment.as_mut() {
            segment.written = None;
        }
        left
    }

    /// When the message showing the open segment is due to be written next, which is
    /// only to move its clock while the chat already shows what the segment says.
    pub(super) fn due(&self, links: Option<&Links>) -> Option<Instant> {
        let segment = self.segment.as_ref()?;
        let quiet = segment.heard + SETTLE;
        match &segment.written {
            None => Some((self.started + REWRITE).max(quiet)),
            Some((written, at)) if *written == segment.text(true, links) => Some(*at + REFRESH),
            Some((_, at)) => Some((*at + rewrite(self.thread.place.chat)).max(quiet)),
        }
    }

    /// When the transcript of a turn sent Escape is next read.
    pub(super) fn stop_due(&self) -> Option<Instant> {
        self.stopping.as_ref().map(|_| Instant::now() + POLL)
    }

    /// When the transcript is next read for what the hooks reported ahead of it.
    pub(super) fn follow_due(&self) -> Option<Instant> {
        (!self.waiting.is_empty()).then(|| Instant::now() + POLL)
    }

    /// Whether what waits can join the turn, which is once the transcript has recorded
    /// every call announced and the words streaming, or at once without a transcript.
    fn caught_up(&self, transcribed: bool) -> bool {
        !transcribed
            || !self
                .waiting
                .iter()
                .any(|waiting| matches!(waiting, Waiting::Announced(_)))
                && self
                    .segment
                    .as_ref()
                    .and_then(|segment| segment.said.as_ref())
                    .is_none_or(|words| !matches!(words, Words::Streamed { .. }))
    }

    /// The run a tool call belongs to, which is the open one until the turn moves past
    /// it and the call reports from the chat.
    fn holding(&mut self, tool_use_id: &str) -> Option<&mut Segment> {
        self.segment
            .iter_mut()
            .chain(self.sealed.iter_mut())
            .find(|segment| segment.calls.iter().any(|call| call.id == tool_use_id))
    }
}

impl Machine {
    fn turn_mut(&mut self, id: &str) -> Option<&mut Turn> {
        self.sessions.get_mut(id)?.turn.as_mut()
    }

    /// Writes `post` into a turn's live message, or posts it in the
    /// turn's thread while there is none. A post past a rich message is a complete
    /// segment, which goes as a markdown file in place of the live message. A message
    /// the bot posts clears its typing, which is shown again at once.
    fn post_live(
        &mut self,
        id: &str,
        thread: Thread,
        live: Option<i64>,
        post: &Post,
    ) -> Option<i64> {
        let posted = if !telegram::fits(&post.markdown) {
            let filed = self
                .telegram
                .post(thread.place, post, Sound::Silent, thread.prompt);
            if filed.is_some()
                && let Some(live) = live
            {
                self.telegram.delete(thread.place.chat, live);
            }
            filed
        } else if let Some(message) = live {
            self.telegram
                .edit(thread.place.chat, message, &post.markdown);
            return Some(message);
        } else {
            self.telegram
                .send(thread.place, &post.markdown, Sound::Silent, thread.prompt)
        };
        if let Some(turn) = self.turn_mut(id)
            && !turn.dialog
        {
            turn.typing = Instant::now();
        }
        posted
    }

    pub(super) fn submitted(&mut self, id: &str, event: &Event) {
        // The answer to the turn before stands above the prompt.
        self.close(id, true);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        // A prompt submitted with nothing running starts at once, so anything still
        // queued was cleared in the terminal and would mispair every later turn.
        let running = session.turn.is_some();
        if !running {
            session.queued.clear();
            if let Some(transcript) = &mut session.transcript {
                transcript.opened();
            }
        }
        let typed = pair(
            &mut session.asked,
            event.prompt.as_deref().unwrap_or_default(),
        );
        // A prompt the daemon typed is already in the chat as the message that asked
        // for it, and that message is what the turn replies to.
        let queued = if let Some(ask) = typed {
            self.telegram.acknowledge(ask.place.chat, ask.message);
            Queued {
                thread: ask.thread(),
                compacts: ask.compacts,
                prompt: ask.text,
            }
        } else {
            // A prompt that starts its turn at once reports that turn's id; a
            // queued one reports the running turn's, and its own is only revealed
            // when it begins.
            let prompt = if running {
                None
            } else {
                event.prompt_id.as_deref()
            };
            let head = session.head(id, prompt);
            let links = Links::new(self.app, id, session.turn.as_ref().and_then(Turn::since));
            let message = hook::message(event, &head, "", links.as_ref());
            let place = session.home(&self.telegram);
            // The phone's owner asked this, so it arrives without a sound.
            let thread = Thread {
                place,
                prompt: self.telegram.post(place, &message, Sound::Silent, None),
            };
            Queued {
                thread,
                compacts: false,
                prompt: event.prompt.clone().unwrap_or_default(),
            }
        };
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.trail.prompt = first_line(
            unreminded(event.prompt.as_deref().unwrap_or_default()),
            PROMPT_MAX,
        );
        session.left(queued.thread.place, queued.thread.prompt);
        if running {
            session.queued.push_back(queued);
        } else {
            session.turn = Some(Turn::new(
                event.prompt_id.clone().unwrap_or_default(),
                &queued,
                &session.dir,
            ));
        }
    }

    /// Opens the turn an event belongs to when the event names one that has not been
    /// seen, which is how a queued prompt's turn begins. False for an event of a turn
    /// that already finished: the three hook processes run at once, so a delta can land
    /// after its own `Stop`, and opening a second turn for it would leave a message
    /// beside the answer showing something else.
    fn turn(&mut self, id: &str, event: &Event) -> bool {
        let Some(session) = self.sessions.get(id) else {
            return false;
        };
        let named = event.prompt_id.as_deref().unwrap_or_default();
        if session.done.as_deref() == Some(named) {
            return false;
        }
        match &session.turn {
            Some(open) if open.prompt_id == named => return true,
            Some(_) => self.seal(id),
            None => self.close(id, true),
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return false;
        };
        let place = session.home(&self.telegram);
        let mut queued = session.queued.pop_front().unwrap_or(Queued {
            thread: Thread {
                place,
                prompt: None,
            },
            compacts: false,
            prompt: String::new(),
        });
        // The prompts queued behind a turn may open the next one together, the one just
        // taken among them.
        if let Some(transcript) = &mut session.transcript {
            let mut opened = transcript.opened();
            if let Some(at) = opened.iter().position(|prompt| *prompt == queued.prompt) {
                opened.remove(at);
            }
            queued.compacts |= unqueue(&mut session.queued, &opened);
        }
        session.turn = Some(Turn::new(named.to_owned(), &queued, &session.dir));
        true
    }

    pub(super) fn delta(&mut self, id: &str, event: &Event) {
        let (Some(message_id), Some(index), Some(delta)) =
            (&event.message_id, event.index, &event.delta)
        else {
            return;
        };
        if self.turn(id, event) {
            self.heard(id, message_id, index, delta.clone());
            self.follow(id);
        }
    }

    /// A delta of the hook message `stream`, which joins the words it streams wherever
    /// they stand. A stream not heard before waits for the transcript to catch up, unless
    /// the transcript has recorded its text already.
    fn heard(&mut self, id: &str, stream: &str, index: u32, delta: String) {
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        if let Some(segment) = turn
            .segment
            .as_mut()
            .filter(|segment| segment.said.as_ref().and_then(Words::stream) == Some(stream))
        {
            if let Some(Words::Streamed { chunks, .. }) = &mut segment.said {
                chunks.insert(index, delta);
                segment.heard = Instant::now();
                self.part(id);
            }
            return;
        }
        if let Some(Words::Recorded {
            stream: claimed,
            text,
        }) = turn
            .segment
            .as_mut()
            .and_then(|segment| segment.said.as_mut())
            && claimed.is_none()
            && text.contains(&delta)
        {
            *claimed = Some(stream.to_owned());
            return;
        }
        if turn
            .sealed
            .iter()
            .any(|sealed| sealed.said.as_ref().and_then(Words::stream) == Some(stream))
        {
            return;
        }
        if let Some(chunks) = turn.waiting.iter_mut().find_map(|waiting| match waiting {
            Waiting::Words(Words::Streamed {
                stream: own,
                chunks,
            }) if own == stream => Some(chunks),
            _ => None,
        }) {
            chunks.insert(index, delta);
            return;
        }
        turn.waiting.push_back(Waiting::Words(Words::Streamed {
            stream: stream.to_owned(),
            chunks: BTreeMap::from([(index, delta)]),
        }));
    }

    /// A run that would overflow the message of the words introducing it goes on in one
    /// of its own, and the words keep theirs.
    fn part(&mut self, id: &str) {
        let since = self
            .sessions
            .get(id)
            .and_then(|session| session.turn.as_ref()?.since());
        let links = Links::new(self.app, id, since);
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        let Some(segment) = turn
            .segment
            .as_mut()
            .filter(|segment| segment.said.is_some() && !segment.calls.is_empty())
            .filter(|segment| {
                let text = segment.text(true, links.as_ref());
                text.len() + FRAME > MAX_BYTES
                    || telegram::blocks(&text) + FRAME_BLOCKS > MAX_BLOCKS
            })
        else {
            return;
        };
        let run = Segment {
            calls: std::mem::take(&mut segment.calls),
            ..Segment::new()
        };
        self.seal(id);
        if let Some(turn) = self.turn_mut(id) {
            turn.segment = Some(run);
        }
    }

    /// A call of the main conversation waits for the transcript to record it, since
    /// `PreToolUse` names no message and fires ahead of the last deltas of the words that
    /// introduce the call and of the narration above it.
    pub(super) fn calling(&mut self, id: &str, event: &Event) {
        let (Some(tool_use_id), Some(_)) = (&event.tool_use_id, &event.tool_name) else {
            return;
        };
        if !self.turn(id, event) {
            return;
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let transcribed = session.transcript.is_some();
        let Some(turn) = session.turn.as_mut() else {
            return;
        };
        if turn.holding(tool_use_id).is_some() {
            return;
        }
        let call = Call::new(tool_use_id.clone(), event.agent_type.clone(), &event.tool());
        let waiting = if transcribed && event.agent_id.is_none() {
            Waiting::Announced(call)
        } else {
            Waiting::Call(call)
        };
        turn.waiting.push_back(waiting);
        self.follow(id);
    }

    /// Brings the turn up to what the transcript recorded, whose text and narration open
    /// segments and whose calls join the open one, so a turn that talked, worked and
    /// talked again leaves two messages in the chat, the first of them holding the run.
    /// What the hooks reported ahead of the transcript joins after that once the
    /// transcript has caught up with it.
    pub(super) fn follow(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if session.turn.is_none() {
            return;
        }
        let transcribed = session.transcript.is_some();
        let blocks = session
            .transcript
            .as_mut()
            .map_or_default(Transcript::recorded);
        for block in blocks {
            self.record(id, block);
        }
        while let Some(waiting) = self
            .turn_mut(id)
            .filter(|turn| turn.caught_up(transcribed))
            .and_then(|turn| turn.waiting.pop_front())
        {
            self.join(id, waiting);
        }
    }

    /// What the transcript never caught up with by the end of the turn joins it in the
    /// order the hooks reported it, which can differ from the terminal's.
    fn flush(&mut self, id: &str) {
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        let left = std::mem::take(&mut turn.waiting);
        if !left.is_empty() {
            log::warn!("{id}: {} reported, never transcribed", left.len());
        }
        for waiting in left {
            self.join(id, waiting);
        }
    }

    fn join(&mut self, id: &str, waiting: Waiting) {
        match waiting {
            Waiting::Words(words) => self.begin(id, words),
            Waiting::Announced(call) | Waiting::Call(call) => self.file(id, call),
        }
    }

    fn record(&mut self, id: &str, block: Block) {
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        match block {
            Block::Text(text) => {
                if let Some(segment) = turn.segment.as_mut()
                    && let Some(words) = segment.said.as_mut()
                    && words.recorded_as(&text)
                {
                    *words = Words::Recorded {
                        stream: words.stream().map(str::to_owned),
                        text,
                    };
                    segment.heard = Instant::now();
                    return;
                }
                let stream = turn
                    .waiting
                    .iter()
                    .position(|waiting| {
                        matches!(waiting, Waiting::Words(words) if words.recorded_as(&text))
                    })
                    .and_then(|at| turn.waiting.remove(at))
                    .and_then(|waiting| match waiting {
                        Waiting::Words(words) => words.stream().map(str::to_owned),
                        Waiting::Announced(_) | Waiting::Call(_) => None,
                    });
                self.begin(id, Words::Recorded { stream, text });
            }
            Block::Narration(text) => self.begin(id, Words::Narration(text)),
            Block::Call {
                id: call,
                name,
                input,
            } => {
                let outcome = turn
                    .waiting
                    .iter()
                    .position(|waiting| {
                        matches!(waiting, Waiting::Announced(announced) if announced.id == call)
                    })
                    .and_then(|at| turn.waiting.remove(at))
                    .and_then(|waiting| match waiting {
                        Waiting::Announced(announced) => Some(announced.outcome),
                        Waiting::Words(_) | Waiting::Call(_) => None,
                    });
                let mut call = Call::new(
                    call,
                    None,
                    &Tool {
                        name: &name,
                        input: &input,
                    },
                );
                if let Some(outcome) = outcome {
                    call.outcome = outcome;
                }
                self.file(id, call);
            }
        }
    }

    /// The open segment is complete, and `words` open the next.
    fn begin(&mut self, id: &str, words: Words) {
        self.seal(id);
        if let Some(turn) = self.turn_mut(id) {
            turn.segment = Some(Segment::saying(words));
        }
    }

    /// A call joins the run of the open segment.
    fn file(&mut self, id: &str, call: Call) {
        if let Some(turn) = self.turn_mut(id) {
            turn.segment
                .get_or_insert_with(Segment::new)
                .calls
                .push(call);
        }
        self.part(id);
    }

    /// How a call went, which reaches the run it belongs to, and the message that run
    /// was posted in once the turn has moved on.
    pub(super) fn called(&mut self, id: &str, event: &Event) {
        let Some(tool_use_id) = event.tool_use_id.as_deref() else {
            return;
        };
        let took = Duration::from_millis(event.duration_ms.unwrap_or_default());
        let printed = |text: &str| {
            if event.tool().mcp() {
                hook::head(text, usize::MAX, RESULT_MAX)
            } else {
                hook::head(text, hook::OUTPUT_LINES, hook::OUTPUT_MAX)
            }
        };
        let outcome = if event.hook_event_name == "PostToolUseFailure" {
            Outcome::Failed(took, printed(event.error.as_deref().unwrap_or("failed")))
        } else {
            match event.result() {
                Produced::Printed(text) => Outcome::Printed(took, printed(&text)),
                Produced::Summed(text) => Outcome::Summed(took, first_line(&text, SUMMARY_MAX)),
            }
        };
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        // A tool this quick reports before its call has taken its place.
        if let Some(call) = turn.waiting.iter_mut().find_map(|waiting| match waiting {
            Waiting::Announced(call) | Waiting::Call(call) if call.id == tool_use_id => Some(call),
            _ => None,
        }) {
            call.outcome = outcome;
            return;
        }
        let Some(segment) = turn.holding(tool_use_id) else {
            return;
        };
        let Some(call) = segment.calls.iter_mut().find(|call| call.id == tool_use_id) else {
            return;
        };
        call.outcome = outcome;
        if segment.posted.is_some() {
            self.amend(id, tool_use_id);
        }
    }

    /// A segment that has stopped receiving text is complete, so it takes the open
    /// message and the elapsed time it finished at, and the next segment opens another.
    /// A segment that said nothing leaves the open message to the one that follows it.
    pub(super) fn seal(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(turn) = session.turn.as_mut() else {
            return;
        };
        let Some(mut segment) = turn.segment.take() else {
            return;
        };
        let text = segment.text(false, Links::new(self.app, id, turn.since()).as_ref());
        if text.is_empty() {
            return;
        }
        let elapsed = turn.started.elapsed();
        let prompt_id = turn.prompt_id.clone();
        let thread = turn.thread;
        let live = turn.live.take();
        let head = session.head(id, Some(&prompt_id));
        // The tag marks a finished turn, and this segment is the middle of one.
        let done = hook::compose(&head, &took(elapsed), "", &text);
        // A segment that ran its course inside one rewrite has no message yet.
        let message = self.post_live(id, thread, live, &done);
        segment.posted = message.map(|message| Posted {
            chat: thread.place.chat,
            message,
            elapsed,
            filed: !telegram::fits(&done.markdown),
        });
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.left(thread.place, message);
        let Some(turn) = session.turn.as_mut() else {
            return;
        };
        turn.sealed.push(segment);
    }

    /// A message the daemon has posted, rewritten with the outcome of a call that
    /// reported after the turn left its run behind.
    fn amend(&mut self, id: &str, member: &str) {
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        let Some(turn) = session.turn.as_ref() else {
            return;
        };
        let Some(segment) = turn.sealed.iter().find(|sealed| sealed.holds(member)) else {
            return;
        };
        let Some(posted) = segment.posted else {
            return;
        };
        let head = session.head(id, Some(&turn.prompt_id));
        let post = hook::compose(
            &head,
            &took(posted.elapsed),
            "",
            &segment.text(false, Links::new(self.app, id, turn.since()).as_ref()),
        );
        let thread = turn.thread;
        if posted.filed {
            self.telegram.refile(posted.chat, posted.message, &post);
            return;
        }
        if telegram::fits(&post.markdown) {
            self.telegram
                .edit(posted.chat, posted.message, &post.markdown);
            return;
        }
        // A rich message cannot become a file, so the file takes its place.
        let Some(filed) = self
            .telegram
            .post(thread.place, &post, Sound::Silent, thread.prompt)
        else {
            return;
        };
        self.telegram.delete(posted.chat, posted.message);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.left(thread.place, Some(filed));
        if let Some(segment) = session
            .turn
            .as_mut()
            .and_then(|turn| turn.sealed.iter_mut().find(|sealed| sealed.holds(member)))
        {
            segment.posted = Some(Posted {
                chat: thread.place.chat,
                message: filed,
                filed: true,
                ..posted
            });
        }
    }

    pub(super) fn finish(&mut self, id: &str, event: &Event) {
        if !self.turn(id, event) {
            return;
        }
        self.follow(id);
        self.flush(id);
        // A segment holding a run keeps its message, and only an assistant message is
        // what this event repeats.
        if self
            .sessions
            .get(id)
            .and_then(|s| s.turn.as_ref())
            .and_then(|t| t.segment.as_ref())
            .is_some_and(|segment| !segment.calls.is_empty())
        {
            self.seal(id);
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let absorbed = session
            .transcript
            .as_mut()
            .map_or_else(Vec::new, Transcript::absorbed);
        let compacts = unqueue(&mut session.queued, &absorbed);
        let Some(turn) = session.turn.take() else {
            return;
        };
        session.done = Some(turn.prompt_id.clone());
        let head = session.head(id, Some(&turn.prompt_id));
        let links = Links::new(self.app, id, turn.since());
        let mut answer = hook::message(event, &head, &took(turn.started.elapsed()), links.as_ref());
        let line = turn.start.as_ref().zip(links).and_then(|(start, links)| {
            review(&links, &start.top, &start.head, ".")
                .inspect_err(|error| log::warn!("changes since {}: {error}", start.head))
                .ok()
                .flatten()
        });
        if let Some(line) = line {
            answer.markdown = format!("{}\n\n{line}", answer.markdown);
        }
        // Only Stop is answered with figures, and only it has a turn's end written. A turn
        // that failed leaves nothing for a compaction to keep.
        let stopped = event.hook_event_name == "Stop";
        if !stopped {
            session.compact = None;
        } else if turn.compacts || compacts {
            session.compact = Some(turn.thread);
        }
        let closing = Closing {
            answer,
            thread: turn.thread,
            live: turn.live,
            until: Instant::now() + CLOSE_WAIT,
        };
        if stopped {
            session.closing = Some(closing);
            self.close(id, false);
        } else {
            self.answer(id, &closing);
        }
    }

    /// Posts the answer waiting to close a turn of session `id`, under the figures of the
    /// turn, once the transcript records its end, `CLOSE_WAIT` has passed, or `now` asks
    /// for it because the session moved on. A session that has not moved on may be idle
    /// for the compaction it has pending.
    pub(super) fn close(&mut self, id: &str, now: bool) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(closing) = &session.closing else {
            return;
        };
        let written = session.transcript.as_mut().is_none_or(Transcript::closed);
        if !now && !written && closing.until > Instant::now() {
            return;
        }
        let mut closing = session.closing.take().expect("an answer waiting");
        let (model, hit, spent) = (session.model.clone(), session.hit(), session.spent());
        let limits = session.config().and_then(|config| self.limits.get(config));
        let context = session.context();
        if let Some(line) = status_line(model.as_deref(), context, hit, spent, limits) {
            closing.answer.markdown = format!("{}\n\n{line}", closing.answer.markdown);
        }
        self.answer(id, &closing);
        if !now {
            self.compact_when_idle(id);
        }
    }

    fn answer(&mut self, id: &str, closing: &Closing) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if let Some(transcript) = &mut session.transcript {
            transcript.ended();
        }
        // The one sound of the turn: the reply is complete and worth coming back to.
        let thread = closing.thread;
        let answer = self
            .telegram
            .post(thread.place, &closing.answer, Sound::Ring, thread.prompt);
        session.left(thread.place, answer);
        // This event carries the last segment's text, so the message that was showing
        // it goes rather than standing above the one that repeats it.
        if let Some(live) = closing.live {
            self.telegram.delete(thread.place.chat, live);
        }
    }

    /// Types `/compact` into session `id` for the compaction it has pending, once no turn
    /// runs and no prompt waits for one, since Escape starts a `/compact` waiting in
    /// Claude Code's queue at once, where `/stop` would mean to cancel it.
    fn compact_when_idle(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if session.turn.is_some() || !session.queued.is_empty() {
            return;
        }
        let Some(thread) = session.compact.take() else {
            return;
        };
        let typed = self.terminal(id).and_then(|pane| {
            pane.deliver("/compact")
                .map_err(|error| format!("tmux: {}", hook::prose(&error)))
        });
        if let Err(error) = typed {
            return self.say(thread.place, &error);
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        if let Some(message) = thread.prompt {
            session.asked.push_back(Ask {
                text: "/compact".to_owned(),
                files: Vec::new(),
                place: thread.place,
                message,
                guest: None,
                stalls: None,
                unreported: false,
                compacts: false,
            });
        }
    }

    /// Says in its thread that session `id` is compacting, since Claude Code shows nothing
    /// else of a compaction until its summary. A `/compact` the daemon typed never reports
    /// as a prompt, so the compaction's start is also what tells the chat it was taken in,
    /// and the summary answers the message that asked for it.
    pub(super) fn compacting(&mut self, id: &str, event: &Event) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let typed = if event.manual() {
            take_typed(&mut session.asked, "compact")
        } else {
            None
        };
        if let Some(Thread {
            place,
            prompt: Some(message),
        }) = typed
        {
            self.telegram.acknowledge(place.chat, message);
        }
        let session = &self.sessions[id];
        let thread = typed.unwrap_or_else(|| self.thread(session));
        let read = session
            .transcript
            .as_ref()
            .map_or(0, |transcript| transcript::length(&transcript.path));
        let prompt = event.prompt_id.clone();
        let said = hook::compose(&session.head(id, prompt.as_deref()), "", "", COMPACTING);
        let notice = self
            .telegram
            .send(thread.place, &said.markdown, Sound::Silent, thread.prompt);
        if let Some(session) = self.sessions.get_mut(id) {
            session.compaction = Some(Compaction {
                thread,
                prompt,
                notice,
                read,
                command: None,
                stopping: None,
            });
        }
    }

    /// A compaction's summary answers the thread it started in, ringing for one that was
    /// asked for, and takes the place of the notice that it was running.
    pub(super) fn compacted(&mut self, id: &str, event: &Event) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let compaction = session.compaction.take();
        let session = &self.sessions[id];
        let thread = compaction
            .as_ref()
            .map_or_else(|| self.thread(session), |compaction| compaction.thread);
        let head = session.head(id, event.prompt_id.as_deref());
        let links = Links::new(self.app, id, session.turn.as_ref().and_then(Turn::since));
        let sound = if event.manual() {
            Sound::Ring
        } else {
            Sound::Silent
        };
        let answer = self.telegram.post(
            thread.place,
            &hook::message(event, &head, "", links.as_ref()),
            sound,
            thread.prompt,
        );
        if let Some(notice) = compaction.and_then(|compaction| compaction.notice) {
            self.telegram.delete(thread.place.chat, notice);
        }
        if let Some(session) = self.sessions.get_mut(id) {
            session.left(thread.place, answer);
        }
    }

    /// Forgets the compaction of session `id`, which ended without a summary, and rewrites
    /// its notice to `outcome`.
    pub(super) fn uncompacted(&mut self, id: &str, outcome: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(compaction) = session.compaction.take() else {
            return;
        };
        let Some(notice) = compaction.notice else {
            return;
        };
        let head = session.head(id, compaction.prompt.as_deref());
        let said = hook::compose(&head, "", "#compact", outcome);
        self.telegram
            .edit(compaction.thread.place.chat, notice, &said.markdown);
    }

    /// Watches the compaction of session `id` for its end without a summary: a failure,
    /// which Claude Code records only in the transcript, and which rings in place of the
    /// notice since the summary would have, or the `/compact` that Escape puts back in the
    /// input box when it cancels the compaction. The daemon clears the box it sent Escape
    /// to, since the next message typed there would go in behind `/compact`, and says in
    /// the thread when the compaction is not cancelled within `STOP_WAIT`.
    pub(super) fn compaction_over(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(compaction) = session.compaction.as_mut() else {
            return;
        };
        if let Some(transcript) = &session.transcript {
            let (entries, read) = transcript::entries(&transcript.path, compaction.read);
            compaction.read = read;
            let failed = entries.iter().find_map(|entry| {
                if command_text(entry).starts_with("<command-name>/compact</command-name>") {
                    compaction.command = entry["uuid"].as_str().map(str::to_owned);
                    return None;
                }
                failure(entry, compaction.command.as_deref()?)
            });
            if let Some(failure) = failed {
                let compaction = session.compaction.take().expect("a compaction");
                let thread = compaction.thread;
                let head = session.head(id, compaction.prompt.as_deref());
                let tag = format!("{} #compact #failed", hook::TAG);
                let said = hook::compose(&head, "", &tag, &hook::prose(&failure));
                let posted =
                    self.telegram
                        .send(thread.place, &said.markdown, Sound::Ring, thread.prompt);
                if let Some(notice) = compaction.notice {
                    self.telegram.delete(thread.place.chat, notice);
                }
                return session.left(thread.place, posted);
            }
        }
        let (Some(until), Some(pane)) = (compaction.stopping, &session.pane) else {
            return;
        };
        if pane.boxes("/compact") {
            if let Err(error) = pane.clear() {
                log::warn!("{id}: tmux: {error}");
            }
            return self.uncompacted(id, "Cancelled");
        }
        if until > Instant::now() {
            return;
        }
        compaction.stopping = None;
        let thread = compaction.thread;
        let text = format!(
            "the compaction did not stop within {}s of Escape",
            STOP_WAIT.as_secs()
        );
        self.telegram
            .send(thread.place, &text, Sound::Silent, thread.prompt);
    }

    /// A `Notification` of a dialog means the session waits on it, and any later event of
    /// the turn means it was answered.
    pub(super) fn dialog(&mut self, id: &str, open: bool) {
        if let Some(turn) = self.turn_mut(id) {
            if turn.dialog && !open {
                turn.typing = Instant::now();
            }
            turn.dialog = open;
        }
    }

    pub(super) fn keep_typing(&mut self, id: &str) {
        let now = Instant::now();
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        if turn.dialog || turn.typing > now {
            return;
        }
        turn.typing = now + TYPING;
        let place = turn.thread.place;
        self.telegram.typing(place);
    }

    /// A session waiting on a dialog rings in the thread of its turn with the screen of
    /// its terminal, since Claude Code words every kind of dialog as a request for
    /// permission, and with a button that attaches to the terminal.
    pub(super) fn asking(&mut self, id: &str, event: &Event) {
        if let Some(kind) = &event.notification_type {
            log::info!("{id}: notification {kind}");
        }
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        let prompt = session.turn.as_ref().map(|turn| turn.prompt_id.clone());
        let head = session.head(id, prompt.as_deref());
        let thread = self.thread(session);
        let pane = session.pane.as_ref();
        let body = format!(
            "waiting on a dialog in the terminal{}",
            pane.map_or_default(fenced)
        );
        let said = hook::compose(&head, "", &event.tag(), &body).markdown;
        let buttons = pane.map_or_default(|pane| attach::button(&self.attach, pane));
        let posted =
            self.telegram
                .buttoned(thread.place, &said, Sound::Ring, thread.prompt, &buttons);
        if let Some(session) = self.sessions.get_mut(id) {
            session.left(thread.place, posted);
        }
    }

    /// Anything else a session reports lands in the thread of the turn it happened in.
    pub(super) fn aside(&mut self, id: &str, event: &Event, sound: Sound) {
        let Some(session) = self.sessions.get(id) else {
            return;
        };
        let prompt = session.turn.as_ref().map(|turn| turn.prompt_id.clone());
        let head = session.head(id, prompt.as_deref());
        let thread = self.thread(session);
        let links = Links::new(self.app, id, session.turn.as_ref().and_then(Turn::since));
        let message = hook::message(event, &head, "", links.as_ref());
        let posted = self
            .telegram
            .post(thread.place, &message, sound, thread.prompt);
        if let Some(session) = self.sessions.get_mut(id) {
            session.left(thread.place, posted);
        }
    }

    /// The open segment as the chat should be showing it: what it has said so far, the
    /// status line under that, and the figures closing an answer under both. The message
    /// holding it is sent once the turn has run long enough to be worth watching, and
    /// rewritten as the segment grows.
    pub(super) fn show(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(turn) = session.turn.as_ref() else {
            return;
        };
        let links = Links::new(self.app, id, turn.since());
        if turn
            .due(links.as_ref())
            .is_none_or(|at| at > Instant::now())
        {
            return;
        }
        let elapsed = turn.started.elapsed();
        let text = turn
            .segment
            .as_ref()
            .expect("a segment falling due")
            .text(true, links.as_ref());
        let head = session.head(id, Some(&turn.prompt_id));
        let live = turn.live;
        let thread = turn.thread;
        let mut footer = status(elapsed, turn.seed);
        let (model, hit, spent) = (session.model.clone(), session.hit(), session.spent());
        let limits = session.config().and_then(|config| self.limits.get(config));
        let context = session.context();
        if let Some(line) = status_line(model.as_deref(), context, hit, spent, limits) {
            footer = format!("{footer}\n\n{line}");
        }
        let mut shown = hook::compose(&head, &took(elapsed), "", &running(&text, &footer));
        // A segment past a rich message reaches the chat as a file once it is complete,
        // and until then the live message keeps the last of it that fitted. A delta can
        // end anywhere in the markdown, so the text is never split at one.
        if !telegram::fits(&shown.markdown) {
            if live.is_some() {
                if let Some(segment) = self.turn_mut(id).and_then(|turn| turn.segment.as_mut()) {
                    segment.written = Some((text, Instant::now()));
                }
                return;
            }
            shown = hook::compose(&head, &took(elapsed), "", &footer);
        }
        let message = self.post_live(id, thread, live, &shown);
        let Some(turn) = self.turn_mut(id) else {
            return;
        };
        turn.live = message;
        if message.is_some()
            && let Some(segment) = turn.segment.as_mut()
        {
            segment.written = Some((text, Instant::now()));
        }
    }

    /// The session a message replying to `replied` would reach, while it runs a turn, or a
    /// compaction where `compaction` holds, and `from` may reach it. The chat hears why
    /// when there is none.
    fn running_session(
        &self,
        from: &Admitted,
        replied: Option<&Message>,
        compaction: bool,
    ) -> Option<(&String, &Session)> {
        let place = from.place;
        let address = match self.addressee(place, replied) {
            Ok(address) => address.filter(|address| address != NEW),
            Err(error) => {
                self.say(place, error);
                return None;
            }
        };
        let Some((id, session)) = address.and_then(|address| self.addressed(&address)) else {
            self.say(place, NOTHING_RUNS);
            return None;
        };
        if !self.reaches(place, &session.dir) {
            return None;
        }
        if session.turn.is_none() && !(compaction && session.compaction.is_some()) {
            self.say(place, NOTHING_RUNS);
            return None;
        }
        Some((id, session))
    }

    /// `/background` sends Ctrl+B to the session a message would reach while it runs a
    /// turn, and marks the message once the key is sent. The turn goes on, and shows the
    /// call it moved as any other.
    pub(super) fn background(&self, from: &Admitted, asked: i64, replied: Option<&Message>) {
        let place = from.place;
        let Some((id, _)) = self.running_session(from, replied, false) else {
            return;
        };
        let sent = self.terminal(id).and_then(|pane| {
            pane.background()
                .map_err(|error| format!("tmux: {}", hook::prose(&error)))
        });
        match sent {
            Ok(()) => self.telegram.acknowledge(place.chat, asked),
            Err(error) => self.say(place, &error),
        }
    }

    /// `/stop` sends Escape to the session a message would reach while it runs a turn or
    /// a compaction, once until the transcript or the input box says whether it stopped,
    /// since a second Escape on an idle prompt opens the `/rewind` picker. The message
    /// `asked` is marked once Escape is sent, or at once while it is stopping.
    pub(super) fn stop(&mut self, from: &Admitted, asked: i64, replied: Option<&Message>) {
        let place = from.place;
        let Some((id, session)) = self.running_session(from, replied, true) else {
            return;
        };
        let id = id.clone();
        let stopping = match &session.turn {
            Some(turn) => turn.stopping.is_some(),
            None => session
                .compaction
                .as_ref()
                .is_some_and(|compaction| compaction.stopping.is_some()),
        };
        if stopping {
            self.telegram.acknowledge(place.chat, asked);
            return;
        }
        if session.turn.is_none() {
            return self.stop_compaction(&id, place, asked);
        }
        let Some(path) = session
            .transcript
            .as_ref()
            .map(|transcript| transcript.path.clone())
        else {
            self.say(place, "the session names no transcript to tell a stop by");
            return;
        };
        let pane = match self.terminal(&id) {
            Ok(pane) => pane,
            Err(error) => {
                self.say(place, &error);
                return;
            }
        };
        // A transcript not written yet holds nothing to leave out.
        let from = transcript::length(&path);
        if let Err(error) = pane.interrupt() {
            self.say(place, &format!("tmux: {}", hook::prose(&error)));
            return;
        }
        self.telegram.acknowledge(place.chat, asked);
        if let Some(turn) = self.turn_mut(&id) {
            turn.stopping = Some(Stopping {
                from,
                until: Instant::now() + STOP_WAIT,
            });
        }
    }

    /// Sends Escape to the compaction of session `id`, which `compaction_over` then watches
    /// end.
    fn stop_compaction(&mut self, id: &str, place: Place, asked: i64) {
        let sent = self.terminal(id).and_then(|pane| {
            pane.interrupt()
                .map_err(|error| format!("tmux: {}", hook::prose(&error)))
        });
        if let Err(error) = sent {
            return self.say(place, &error);
        }
        self.telegram.acknowledge(place.chat, asked);
        if let Some(compaction) = self
            .sessions
            .get_mut(id)
            .and_then(|session| session.compaction.as_mut())
        {
            compaction.stopping = Some(Instant::now() + STOP_WAIT);
        }
    }

    /// Ends a turn its transcript shows interrupted since Escape was sent, as `Stop`
    /// would, and says in its thread that it did not stop once `STOP_WAIT` has passed
    /// without that.
    pub(super) fn stopped(&mut self, id: &str) {
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let (Some(turn), Some(transcript)) = (session.turn.as_mut(), &session.transcript) else {
            return;
        };
        let Some(stopping) = &turn.stopping else {
            return;
        };
        if interrupted(&transcript.path, stopping.from) {
            self.interrupted(id);
            return;
        }
        if stopping.until > Instant::now() {
            return;
        }
        turn.stopping = None;
        let thread = turn.thread;
        let text = format!(
            "the turn did not stop within {}s of Escape",
            STOP_WAIT.as_secs()
        );
        self.telegram
            .send(thread.place, &text, Sound::Silent, thread.prompt);
    }

    /// What the open segment said stays, and the message showing it running goes. The
    /// press that asked for this is what the chat was waiting on, so it makes no sound.
    fn interrupted(&mut self, id: &str) {
        self.seal(id);
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        let Some(turn) = session.turn.take() else {
            return;
        };
        session.done = Some(turn.prompt_id.clone());
        session.compact = None;
        if let Some(transcript) = &mut session.transcript {
            transcript.ended();
        }
        let head = session.head(id, Some(&turn.prompt_id));
        let message = hook::compose(
            &head,
            &took(turn.started.elapsed()),
            "#interrupted",
            "Interrupted",
        )
        .markdown;
        let thread = turn.thread;
        let posted = self
            .telegram
            .send(thread.place, &message, Sound::Silent, thread.prompt);
        session.left(thread.place, posted);
        if let Some(live) = turn.live {
            self.telegram.delete(thread.place.chat, live);
        }
    }
}

/// The text of a transcript `entry` recording a command of Claude Code, which an entry of
/// a command queued during a turn holds at its top level.
fn command_text(entry: &serde_json::Value) -> &str {
    entry["content"]
        .as_str()
        .or_else(|| entry["message"]["content"].as_str())
        .unwrap_or_default()
}

/// The error a transcript `entry` records for the command whose entry is `command`, when
/// the command failed, such as `/compact` with too little to compact. Claude Code writes
/// the output of a command that succeeded as a user entry, except for a command it
/// carried out after the turn it was typed during.
fn failure(entry: &serde_json::Value, command: &str) -> Option<String> {
    if entry["type"] != "system"
        || entry["subtype"] != "local_command"
        || entry["parentUuid"] != command
    {
        return None;
    }
    let content = command_text(entry);
    let output = content
        .strip_prefix("<local-command-stdout>")
        .and_then(|rest| rest.strip_suffix("</local-command-stdout>"));
    Some(output.unwrap_or(content).trim().to_owned())
}

/// True once the transcript at `path` holds an interruption written past byte `from`.
fn interrupted(path: &Path, from: u64) -> bool {
    transcript::entries(path, from)
        .0
        .iter()
        .filter(|entry| entry["type"] == "user")
        .filter_map(|entry| entry["message"]["content"].as_array())
        .flatten()
        .any(|part| {
            part["text"]
                .as_str()
                .is_some_and(|text| text.starts_with(INTERRUPTED))
        })
}

/// The line linking to the changes since `since` of the working tree at `top`, which
/// `path` names in the session's directory, `None` when nothing changed.
pub(super) fn review(
    links: &Links,
    top: &Path,
    since: &str,
    path: &str,
) -> Result<Option<String>, String> {
    let summary = changes::summary(top, since)?;
    if summary.files == 0 {
        return Ok(None);
    }
    let link = links
        .changes(since, path)
        .ok_or("the link would be longer than Telegram passes on")?;
    Ok(Some(format!(
        "[Review changes: {}]({link})",
        counted(&summary)
    )))
}

/// How a review link counts its changes, as `3 commits, 5 files, +120 -30`.
fn counted(summary: &Summary) -> String {
    let plural =
        |count: usize, noun: &str| format!("{count} {noun}{}", if count == 1 { "" } else { "s" });
    let commits = if summary.commits == 0 {
        String::new()
    } else {
        format!("{}, ", plural(summary.commits, "commit"))
    };
    format!(
        "{commits}{}, +{} -{}",
        plural(summary.files, "file"),
        summary.added,
        summary.removed
    )
}

/// Takes each prompt Claude Code took in, by its text, out of `queued`, and whether one of
/// them asked for a compaction.
fn unqueue(queued: &mut VecDeque<Queued>, taken: &[String]) -> bool {
    let mut compacts = false;
    for prompt in taken {
        if let Some(at) = queued.iter().position(|queued| queued.prompt == *prompt) {
            compacts |= queued.remove(at).is_some_and(|queued| queued.compacts);
        }
    }
    compacts
}

/// What the daemon typed as a prompt, when the daemon is the one that typed it.
/// Anything asked before the match never reached a prompt, so it goes with the match,
/// except unreported text whose input box the daemon has yet to check.
fn pair(asked: &mut VecDeque<Ask>, prompt: &str) -> Option<Ask> {
    let at = asked.iter().position(|ask| ask.text == prompt)?;
    let mut before: Vec<Ask> = asked.drain(..=at).collect();
    let matched = before.pop()?;
    let unchecked = before
        .into_iter()
        .rev()
        .filter(|ask| ask.unreported && ask.stalls.is_some());
    for ask in unchecked {
        asked.push_front(ask);
    }
    Some(matched)
}

/// The command `/<name>` the daemon typed into a session and Claude Code has yet to carry
/// out, which it never reports as a prompt.
fn typed<'a>(asked: &'a VecDeque<Ask>, name: &str) -> Option<&'a Ask> {
    asked.iter().find(|ask| {
        ask.text
            .strip_prefix('/')
            .and_then(|rest| rest.strip_prefix(name))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    })
}

/// Takes the command `/<name>` the daemon typed into a session once Claude Code carried
/// it out, along with everything typed before it.
pub(super) fn take_typed(asked: &mut VecDeque<Ask>, name: &str) -> Option<Thread> {
    let text = typed(asked, name)?.text.clone();
    pair(asked, &text).as_ref().map(Ask::thread)
}

/// Where a turn starts in the list of status words, so two turns running at once do not
/// step through it together.
fn seed(prompt_id: &str) -> u64 {
    let mut hasher = DefaultHasher::new();
    prompt_id.hash(&mut hasher);
    hasher.finish() % WORDS.len() as u64
}

/// A group's id is negative.
fn rewrite(chat: i64) -> Duration {
    if chat < 0 { GROUP_REWRITE } else { REWRITE }
}

/// The body of the message showing an open segment: what it has said, then the status
/// line, which is what a turn spending minutes in tool calls reads by.
fn running(text: &str, status: &str) -> String {
    if text.is_empty() {
        status.to_owned()
    } else {
        format!("{text}\n\n{status}")
    }
}

/// The word changes once per refresh, so a turn sitting in a long tool call keeps
/// showing a line that differs from the last one.
pub(super) fn status(elapsed: Duration, seed: u64) -> String {
    let step = seed + elapsed.as_secs() / REFRESH.as_secs();
    let word = WORDS[usize::try_from(step).expect("a turn's seconds") % WORDS.len()];
    format!("✻ {word}… ({})", took(elapsed).trim())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_line_names_the_elapsed_time_and_moves_on_every_refresh() {
        let word = |seconds| {
            status(Duration::from_secs(seconds), 1)
                .split('…')
                .next()
                .expect("a word")
                .to_owned()
        };
        assert!(status(Duration::from_secs(80), 1).ends_with("… (1m20s)"));
        assert!(status(Duration::ZERO, 1).starts_with('✻'));
        assert_eq!(word(0), word(REFRESH.as_secs() - 1));
        assert_ne!(word(0), word(REFRESH.as_secs()));
        assert_ne!(status(Duration::ZERO, 1), status(Duration::ZERO, 2));
    }

    #[test]
    fn a_group_is_rewritten_less_often_than_a_private_chat() {
        assert_eq!(rewrite(-1001), GROUP_REWRITE);
        assert_eq!(rewrite(7), REWRITE);
    }

    #[test]
    fn a_seed_is_stable_per_turn_and_lands_on_a_word() {
        assert_eq!(seed("turn_1"), seed("turn_1"));
        assert_ne!(seed("turn_1"), seed("turn_2"));
        assert!(seed("") < WORDS.len() as u64);
    }

    #[test]
    fn deltas_arriving_out_of_order_still_read_in_order() {
        let mut segment = Segment::saying(Words::Streamed {
            stream: "m1".to_owned(),
            chunks: BTreeMap::new(),
        });
        if let Some(Words::Streamed { chunks, .. }) = &mut segment.said {
            chunks.insert(2, "third".to_owned());
            chunks.insert(0, "first ".to_owned());
            chunks.insert(1, "second ".to_owned());
        }
        assert_eq!(segment.text(true, None), "first second third");
        // The run the words introduce stands under them.
        segment.calls.push(Call {
            id: "toolu_1".to_owned(),
            agent: None,
            name: "Read".to_owned(),
            description: String::new(),
            subject: "a".to_owned(),
            arguments: None,
            outcome: Outcome::Summed(Duration::from_secs(1), String::new()),
        });
        assert_eq!(
            segment.text(true, None),
            "first second third\n\n● **Read**  `a` **1s**"
        );
    }

    const HERE: Place = Place {
        chat: 7,
        topic: None,
    };

    #[test]
    fn a_prompt_klaudo_typed_is_paired_with_the_message_that_asked_for_it() {
        let ask = |text: &str, message| Ask {
            text: text.to_owned(),
            files: Vec::new(),
            place: HERE,
            message,
            guest: None,
            stalls: None,
            unreported: false,
            compacts: false,
        };
        let mut asked = VecDeque::from([ask("first", 1), ask("second", 2)]);
        assert_eq!(pair(&mut asked, "second").map(|ask| ask.message), Some(2));
        assert!(asked.is_empty());

        let mut asked = VecDeque::from([ask("from the phone", 3)]);
        assert!(pair(&mut asked, "typed in the terminal").is_none());
        assert_eq!(asked.len(), 1);
    }

    #[test]
    fn a_failure_is_the_output_of_the_command_it_follows_written_as_a_system_entry() {
        let entry = |kind: &str, parent: &str, content: &str| serde_json::json!({"type": kind, "subtype": "local_command", "parentUuid": parent, "content": content});
        let failed = "<local-command-stdout>Not enough messages to compact.</local-command-stdout>";
        assert_eq!(
            failure(&entry("system", "c", failed), "c").as_deref(),
            Some("Not enough messages to compact.")
        );
        assert_eq!(failure(&entry("system", "r", failed), "c"), None);
        assert_eq!(failure(&entry("user", "c", failed), "c"), None);
    }

    #[test]
    fn a_command_klaudo_typed_is_found_with_or_without_arguments() {
        let found = |texts: &[&str]| {
            let asked = VecDeque::from_iter(texts.iter().zip(1..).map(|(text, message)| Ask {
                text: (*text).to_owned(),
                files: Vec::new(),
                place: HERE,
                message,
                guest: None,
                stalls: None,
                unreported: false,
                compacts: false,
            }));
            typed(&asked, "compact").map(|ask| ask.message)
        };
        assert_eq!(found(&["/compactor", "/compact"]), Some(2));
        assert_eq!(found(&["/compact keep the plan"]), Some(1));
        assert_eq!(found(&["compact it"]), None);
    }
}
