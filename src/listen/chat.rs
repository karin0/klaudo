//! Messages and presses from the chat, and the terminals they are typed into.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use telegrafo::{CallbackQuery, Entity, Message, RichText, User};

use crate::hook;
use crate::telegram::{Admitted, Place, Sound};
use crate::tmux::{self, Pane, Start};

use super::render::code;
use super::skills::Skill;
use super::turn::{Ask, Stall, Thread, take_typed};
use super::{
    Awaiting, ENTER_AGAIN, Last, Machine, Opening, Own, STALL, Session, Trail, now_millis,
};
use super::{attach, issues, transcript};

/// What a message from the chat addresses when it opens a conversation rather than
/// continuing one.
pub(super) const NEW: &str = "new";
const RESUME: &str = "resume";
const CLEAR: &str = "clear";
const USAGE: &str = "usage";
const DIFF: &str = "diff";
const SPLIT: &str = "split";
/// Claude Code's own command, which the daemon types into the terminal like any prompt.
pub(super) const BRANCH: &str = "branch";
pub(super) const ATTACH: &str = "attach";
pub(super) const ISSUES: &str = "issues";
const STOP: &str = "stop";
const BACKGROUND: &str = "background";
const REWIND: &str = "rewind";
pub(super) const EXIT: &str = "exit";

const CANCEL: &str = "cancel";
/// What the button confirming a branch of a session outside tmux carries ahead of its id.
const FORK: &str = "fork";
/// What a button picking one session of a `/resume` menu carries ahead of its id.
const SESSION: &str = "session";
/// What the button leading a `/resume` menu of sessions back to its projects carries.
const PROJECTS: &str = "projects";
/// The name a photo is saved under, since Telegram sends every photo as a JPEG.
const PHOTO: &str = "photo.jpg";
/// The name a document its sender gave no name is saved under.
const DOCUMENT: &str = "document";
/// What a `/resume` menu of projects reads.
const RESUMING: &str = "Resume a conversation in:";
/// What the chat's command menu offers, each with the line it is listed under.
pub(super) const COMMANDS: &[(&str, &str)] = &[
    (NEW, "Open a conversation in a directory"),
    (
        CLEAR,
        "Open a conversation in the project of the one it replies to",
    ),
    (RESUME, "Resume a recent conversation"),
    (STOP, "Interrupt the turn of the conversation it replies to"),
    (
        BACKGROUND,
        "Move the running shell command of the conversation it replies to into the background",
    ),
    (
        SPLIT,
        "Move the conversation it replies to into a topic of its own",
    ),
    (
        BRANCH,
        "Branch the conversation it replies to into a topic of its own, or with a path from ~ or / [name] into that directory",
    ),
    (
        REWIND,
        "Copy the conversation up to the end of the turn it replies to",
    ),
    (
        USAGE,
        "Show the plan's limits and the context of the conversation it replies to",
    ),
    (
        DIFF,
        "Link the unpushed changes of a directory, or of the conversation it replies to",
    ),
    (
        ISSUES,
        "List the issues of the project of the conversation it replies to, or file the text after it as one",
    ),
    (
        ATTACH,
        "Open the terminal of the conversation it replies to",
    ),
    ("compact", "Compact the conversation it replies to"),
    (
        CANCEL,
        "Close the reply box an earlier message keeps opening",
    ),
    (
        EXIT,
        "End every conversation in a window the bot opened, unless one is busy",
    ),
];

/// What a guest's `/exit` is answered with.
const EXIT_GUEST: &str = "a guest cannot end the conversations";

/// What a message reaching no session is answered with.
pub(super) const NOTHING_RAN: &str = "no session has run here; `/new <directory>` opens one";

/// What a message to a session waiting on a dialog is answered with.
pub(super) const IN_DIALOG: &str = "that conversation waits on a dialog in its terminal, which the \
    Enter after a reply would answer with its default choice. Answer it with /attach or \
    cancel it with /stop, then send this again.";

/// How many choices a menu offers, which a phone shows without scrolling.
const MENU_MAX: usize = 8;

impl Machine {
    /// A session is ready for input once it says so, which is after the dialog that
    /// asks whether its folder is trusted. A conversation opened from the chat is
    /// waiting for exactly this to type its first prompt. A resumed session takes every
    /// ask that waited for it, while each ask that opened a new conversation had a
    /// window of its own.
    pub(super) fn started(&mut self, id: &str) {
        let Some((dir, pane)) = self
            .sessions
            .get(id)
            .map(|session| (session.dir.clone(), session.pane.clone()))
        else {
            return;
        };
        let waiting = self.waiting(id, &dir, pane.as_ref());
        let asks: Vec<Ask> = waiting
            .into_iter()
            .rev()
            .filter_map(|index| match self.opening.remove(index).ask {
                Awaiting::Prompt(ask) => Some(ask),
                Awaiting::Terminal(_) | Awaiting::Branch(_) => None,
            })
            .collect();
        for ask in asks.into_iter().rev() {
            let place = ask.place;
            if let Err(error) = self.send(id, ask) {
                self.say(place, &error);
            }
        }
    }

    /// The positions in `opening` of the asks waiting for session `id` in `dir`, in
    /// `pane`, in order: every one resuming it or branching into its pane, or with none,
    /// the oldest that opened a new conversation in `dir`.
    pub(super) fn waiting(&self, id: &str, dir: &Path, pane: Option<&Pane>) -> Vec<usize> {
        let claimed: Vec<usize> = (0..self.opening.len())
            .filter(|&index| {
                let opening = &self.opening[index];
                match &opening.start {
                    Start::Resume(resumed) => resumed == id,
                    Start::Fork { .. } => pane == Some(&opening.pane),
                    Start::New => false,
                }
            })
            .collect();
        if !claimed.is_empty() {
            return claimed;
        }
        self.opening
            .iter()
            .position(|opening| opening.start == Start::New && opening.dir == dir)
            .into_iter()
            .collect()
    }

    /// Carries out `text` where it is one of the daemon's own commands, which reach no
    /// session, and says whether it was one. Only `/new`, `/diff`, `/issues` and
    /// `/branch` with a path take an argument, so another command followed by text is a
    /// prompt that mentions it, and `/branch` otherwise goes to Claude Code.
    fn commanded(
        &mut self,
        from: &Admitted,
        text: &Written,
        carrier: i64,
        replied: Option<&Message>,
    ) -> bool {
        let place = from.place;
        match command(&text.shown) {
            Some((NEW, "")) => {
                let lead = self.reached(place, replied);
                if let Some(buttons) = self.choices(place, NEW, lead) {
                    self.telegram
                        .menu(place, "Open a conversation in:", &buttons);
                }
            }
            Some((NEW, argument)) => {
                self.anchor(from, argument);
            }
            Some((CLEAR, "")) => {
                if let Some(dir) = self.reached(place, replied) {
                    self.anchor(from, &tilde(dir));
                } else {
                    self.say(place, NOTHING_RAN);
                }
            }
            Some((RESUME, "")) => {
                self.resume(from, self.reached(place, replied));
            }
            Some((USAGE, "")) => {
                self.usage(from, carrier, replied);
            }
            Some((DIFF, argument)) => {
                self.diff(from, carrier, replied, argument);
            }
            Some((STOP, "")) => {
                self.stop(from, carrier, replied);
            }
            Some((BACKGROUND, "")) => {
                self.background(from, carrier, replied);
            }
            Some((REWIND, "")) => {
                self.rewind(from, carrier, replied);
            }
            Some((SPLIT, "")) => {
                self.split_off(from, replied);
            }
            Some((BRANCH, argument)) if argument.starts_with(['~', '/']) => {
                self.branch_into(from, carrier, replied, argument);
            }
            Some((CANCEL, "")) => {
                self.telegram.unanchor(place, "closed the reply box");
            }
            Some((EXIT, "")) if from.guest.is_some() => {
                self.say(place, EXIT_GUEST);
            }
            Some((EXIT, "")) => {
                self.exit(place, carrier);
            }
            Some((ISSUES, _)) if from.guest.is_some() => {
                self.say(place, issues::GUEST);
            }
            // The issue keeps the links and code of the message.
            Some((ISSUES, _)) => {
                let argument = command(&text.marked).map_or("", |(_, argument)| argument);
                self.issues(place, carrier, replied, argument);
            }
            Some((ATTACH, "")) if from.guest.is_some() => {
                self.say(place, attach::GUEST);
            }
            Some((ATTACH, "")) => {
                self.attach(place, carrier, replied);
            }
            _ => return false,
        }
        true
    }

    /// `/exit` closes the window of every session in a window the daemon opened, which
    /// ends the session, so a reply resumes it on the Claude Code installed by then. While
    /// any of them is busy, or a window has yet to start its session, it closes none and
    /// lists those instead. Another window in the daemon's tmux session, such as one the
    /// user opened there, stays open. The message `asked` is marked once every window is
    /// closed.
    fn exit(&mut self, place: Place, asked: i64) {
        let owned: Vec<(&String, &Session)> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.pane.as_ref().is_some_and(Pane::owned))
            .collect();
        let busy: Vec<String> = owned
            .iter()
            .filter(|(_, session)| session.busy())
            .map(|(id, session)| {
                format!(
                    "{} in {}",
                    code(&hook::address(id, None)),
                    code(&tilde(&session.dir))
                )
            })
            .chain(
                self.opening
                    .iter()
                    .map(|opening| format!("a window starting in {}", code(&tilde(&opening.dir)))),
            )
            .collect();
        if !busy.is_empty() {
            let text = format!(
                "closed no window, since these are busy: {}",
                busy.join(", ")
            );
            return self.say(place, &text);
        }
        if owned.is_empty() {
            return self.say(place, "no window the bot opened is open");
        }
        let ended = owned.len();
        let failed: Vec<String> = owned
            .iter()
            .filter_map(|(id, session)| {
                let pane = session.pane.as_ref().expect("an owned pane");
                let error = pane.close().err()?;
                Some(format!(
                    "{}: {}",
                    code(&hook::address(id, None)),
                    hook::prose(&error)
                ))
            })
            .collect();
        if !failed.is_empty() {
            return self.say(place, &format!("tmux: {}", failed.join(", ")));
        }
        self.telegram.acknowledge(place.chat, asked);
        let noun = if ended == 1 {
            "conversation"
        } else {
            "conversations"
        };
        self.say(place, &format!("closed the windows of {ended} {noun}"));
    }

    /// A message from the chat, or the messages of an album, which go as one. What the
    /// first replies to says where they go: a message from a session reaches that
    /// session, and the message `/new` left behind opens a conversation in the directory
    /// it names. A message replying to nothing goes to the most recent session in its
    /// place.
    pub(super) fn chat(&mut self, parts: &[Message]) {
        let message = &parts[0];
        let Some(from) = self.admitted(message.from.as_ref(), message) else {
            return;
        };
        let place = from.place;
        let (text, files) = match self.attached(parts) {
            Ok(attached) => attached,
            Err(error) => return self.say(place, &error),
        };
        if text.shown.is_empty() && files.is_empty() {
            return;
        }
        let carrier = message.id;
        let replied = message.replied.as_deref();
        if files.is_empty() && self.commanded(&from, &text, carrier, replied) {
            return;
        }
        let ask = Ask {
            text: to_type(message, &text),
            files,
            place,
            message: carrier,
            guest: from.guest,
            stalls: None,
            unreported: false,
            compacts: false,
        };
        // A session that exited without saying so is resumed rather than typed into.
        self.sweep();
        let addressee = self.addressee(place, replied);
        let by = match replied.filter(|replied| replied.opened.is_none()) {
            Some(replied) => format!("reply to {}", replied.id),
            None => "latest".to_owned(),
        };
        let to = match &addressee {
            Ok(Some(address)) => address.as_str(),
            Ok(None) => "nothing",
            Err(error) => error,
        };
        log::info!(
            "chat {}/{:?}/{carrier} -> {to} by {by}",
            place.chat,
            place.topic
        );
        match addressee {
            Ok(Some(address)) if address == NEW => match replied.and_then(body) {
                // Anyone in the chat can write a message shaped like an anchor, and a
                // `..` in its directory would pass the check of the chat's projects.
                Some(body) => match expand(&body) {
                    Some(cwd) => {
                        if self.reaches(place, &cwd) {
                            let opening =
                                format!("opening a conversation in {}", code(&tilde(&cwd)));
                            match self.open(cwd, Start::New, Awaiting::Prompt(ask)) {
                                // The anchor's reply box would send every later message
                                // of the topic to a conversation of its own.
                                Ok(_) => {
                                    self.telegram.unanchor(place, &opening);
                                }
                                Err(error) => self.say(place, &error),
                            }
                        }
                    }
                    None => self.say(place, &format!("{} is not a directory", code(&body))),
                },
                None => self.say(place, "that anchor names no directory"),
            },
            Ok(Some(address)) => {
                if let Err(error) = self.send(&address, ask) {
                    self.say(place, &error);
                }
            }
            Ok(None) => self.say(place, NOTHING_RAN),
            Err(error) => self.say(place, error),
        }
    }

    /// The text of `parts`, a message or the messages of an album, and the file each
    /// carries, saved under the daemon's state directory. Telegram puts an album's
    /// caption on one of its messages.
    fn attached(&self, parts: &[Message]) -> Result<(Written, Vec<PathBuf>), String> {
        let text = parts
            .iter()
            .find_map(|part| {
                let (text, entities) = match &part.text {
                    Some(text) => (text, &part.entities),
                    None => (part.caption.as_ref()?, &part.caption_entities),
                };
                Some(Written::new(text, entities)).filter(|text| !text.shown.is_empty())
            })
            .unwrap_or_default();
        let files = parts
            .iter()
            .filter_map(|part| self.keep(part).transpose())
            .collect::<Result<_, _>>()?;
        Ok((text, files))
    }

    /// Saves the file `message` carries, the largest size of a photo or a document, as
    /// `files/<file_unique_id>/<name>` and gives that path. The same file sent again
    /// lands on the same path.
    fn keep(&self, message: &Message) -> Result<Option<PathBuf>, String> {
        let (id, unique, name) = match (message.photo.last(), &message.document) {
            (Some(photo), _) => (&photo.file_id, &photo.file_unique_id, PHOTO.to_owned()),
            (None, Some(document)) => (
                &document.file_id,
                &document.file_unique_id,
                document
                    .file_name
                    .as_deref()
                    .map_or_else(|| DOCUMENT.to_owned(), file_name),
            ),
            (None, None) => return Ok(None),
        };
        // Telegram writes a unique id in URL-safe Base64.
        let dir = self.files.join(unique);
        let path = dir.join(name);
        std::fs::create_dir_all(&dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        self.telegram
            .save(id, &path)
            .map_err(|error| format!("{} could not be saved: {error}", code(&tilde(&path))))?;
        Ok(Some(path))
    }

    /// Where a message goes: the session or anchor the message it replies to names, or
    /// for a message replying to nothing, the most recent session in its place.
    pub(super) fn addressee(
        &self,
        place: Place,
        replied: Option<&Message>,
    ) -> Result<Option<String>, &'static str> {
        // A message in a topic that replies to nothing replies to the service message
        // that opened the topic.
        match replied.filter(|replied| replied.opened.is_none()) {
            Some(replied) => address(replied)
                .map(Some)
                .ok_or("the message replied to names no session"),
            None => Ok(self.latest(place)),
        }
    }

    /// The directory of the session a message would reach, which leads a menu it asks for.
    fn reached(&self, place: Place, replied: Option<&Message>) -> Option<&Path> {
        let id = self.addressee(place, replied).ok()??;
        self.known()
            .find(|(known, _, _)| known.starts_with(&id))
            .map(|(_, dir, _)| dir)
    }

    /// Who sent a message and where, when it is one to act on.
    fn admitted(&self, sender: Option<&User>, message: &Message) -> Option<Admitted> {
        let admitted = self.telegram.accepts(sender, message);
        if admitted.is_none() {
            // The ids to put in the config are read from here.
            log::info!(
                "ignored: chat {} {:?} from {:?}",
                message.chat.id,
                message.chat.title.as_deref().unwrap_or_default(),
                sender.map(|sender| sender.id)
            );
        }
        admitted
    }

    /// Whether a message in `place` may reach the sessions in `dir`, which one that may
    /// not is answered with.
    pub(super) fn reaches(&self, place: Place, dir: &Path) -> bool {
        self.holds(place, dir)
            .inspect_err(|error| self.say(place, error))
            .is_ok()
    }

    /// Whether `dir` belongs to the chat of `place`, the one place its sessions live in.
    /// A guest is answered only in a group that lists them, so a project of that group is
    /// open to them.
    pub(super) fn holds(&self, place: Place, dir: &Path) -> Result<(), String> {
        if self.telegram.chat(dir) == place.chat {
            Ok(())
        } else {
            Err(format!("{} belongs to another chat", code(&tilde(dir))))
        }
    }

    /// A button pressed on a menu. Its label is what it picks, so a menu posted before a
    /// restart still works.
    pub(super) fn press(&mut self, press: &CallbackQuery) {
        self.telegram.answer(&press.id);
        let (Some(message), Some(data)) = (&press.message, press.data.as_deref()) else {
            return;
        };
        let Some(from) = self.admitted(Some(&press.from), message) else {
            return;
        };
        let place = from.place;
        let menu = message.id;
        let Some(label) = label(message, data) else {
            return;
        };
        if data == PROJECTS {
            if let Some(buttons) = self.choices(place, RESUME, None) {
                self.telegram.remenu(place.chat, menu, RESUMING, &buttons);
            }
            return;
        }
        match data.split_once(' ') {
            // An anchor opens the reply box only as it arrives, so it is a message of
            // its own, and a menu left behind is one mistaken press from a second one.
            Some((NEW, _)) => {
                if self.anchor(&from, &label).is_some() {
                    self.telegram.delete(place.chat, menu);
                }
            }
            Some((RESUME, _)) => {
                if let Some((text, buttons)) = self.conversations(&from, &label) {
                    self.telegram.remenu(place.chat, menu, &text, &buttons);
                }
            }
            Some((FORK, id)) => self.fork(&from, press.from.id, message, id),
            Some((ATTACH, pane)) => self.attach_window(&from, pane),
            Some((SESSION, id)) => {
                if let Some(anchor) = self.resumption(&from, id) {
                    self.summon(
                        id,
                        Thread {
                            place,
                            prompt: Some(anchor),
                        },
                    );
                    self.telegram.delete(place.chat, menu);
                }
            }
            _ => log::warn!("press: {data}"),
        }
    }

    /// The directories the sessions of `chat` ran in, `lead` first and then the most
    /// recent.
    fn projects(&self, chat: i64, lead: Option<&Path>) -> Vec<PathBuf> {
        let mut recent: Vec<(Option<u64>, &Path)> = self
            .known()
            .map(|(_, dir, trail)| (trail.at(), dir))
            .collect();
        recent.sort_by_key(|(at, _)| std::cmp::Reverse(*at));
        let mut projects: Vec<PathBuf> = Vec::new();
        for dir in lead
            .into_iter()
            .chain(recent.into_iter().map(|(_, dir)| dir))
        {
            if self.telegram.chat(dir) == chat
                && dir.is_dir()
                && !projects.iter().any(|project| project == dir)
            {
                projects.push(dir.to_owned());
            }
        }
        projects.truncate(MENU_MAX);
        projects
    }

    /// The directory an argument of `/new` or `/diff` in `chat` stands for: a path from
    /// `~` or `/` as typed, or else the most recent project of the chat the argument
    /// names, or else the path from home.
    pub(super) fn located(&self, chat: i64, argument: &str) -> Option<PathBuf> {
        if argument.is_empty() || argument.starts_with(['~', '/']) {
            return expand(argument);
        }
        let named = self
            .projects(chat, None)
            .into_iter()
            .find(|project| project.file_name() == Some(OsStr::new(argument)));
        named.or_else(|| expand(&format!("~/{argument}")))
    }

    /// Every session the daemon knows of, running or exited, with where it ran and its
    /// trail.
    pub(super) fn known(&self) -> impl Iterator<Item = (&str, &Path, &Trail)> {
        self.sessions
            .iter()
            .map(|(id, session)| (id.as_str(), session.dir.as_path(), &session.trail))
            .chain(
                self.ended
                    .iter()
                    .map(|ended| (ended.id.as_str(), ended.dir.as_path(), &ended.trail)),
            )
    }

    /// Where a session new to the daemon in `dir` starts out: where the project's most
    /// recent session stands, or else a topic opened for the project.
    pub(super) fn starting(&self, dir: &Path) -> Place {
        self.inherited(dir).unwrap_or_else(|| {
            let chat = self.telegram.chat(dir);
            let topic = self
                .topical
                .contains(&chat)
                .then(|| self.telegram.topic(chat, &hook::name(dir)))
                .flatten();
            Place { chat, topic }
        })
    }

    /// The place in the project's chat of the project's most recent session, which a
    /// session in a topic of its own stands for in the place it left, so a conversation
    /// restarted in a project stays in its topic. In a chat split into topics, a place
    /// outside every topic is passed over, so a project gets a topic of its own.
    pub(super) fn inherited(&self, dir: &Path) -> Option<Place> {
        let chat = self.telegram.chat(dir);
        let topical = self.topical.contains(&chat);
        self.known()
            .filter(|(_, known, _)| *known == dir)
            .filter_map(|(_, _, trail)| trail.standing())
            .filter(|&(place, _)| place.chat == chat && (place.topic.is_some() || !topical))
            .max_by_key(|&(_, at)| at)
            .map(|(place, _)| place)
    }

    /// A `/resume` menu: the sessions of the project `lead`, or with none, the projects
    /// of the chat `place` is in.
    fn resume(&self, from: &Admitted, lead: Option<&Path>) {
        let place = from.place;
        let menu = match lead {
            Some(dir) => self.conversations(from, &tilde(dir)),
            None => self
                .choices(place, RESUME, None)
                .map(|buttons| (RESUMING.to_owned(), buttons)),
        };
        if let Some((text, buttons)) = menu {
            self.telegram.menu(place, &text, &buttons);
        }
    }

    /// The text and buttons of a menu of a project's sessions, the last button leading
    /// back to the projects.
    fn conversations(
        &self,
        from: &Admitted,
        label: &str,
    ) -> Option<(String, Vec<(String, String)>)> {
        let place = from.place;
        let Some(dir) = expand(label) else {
            self.say(place, &format!("{} is not a directory", code(label)));
            return None;
        };
        if !self.reaches(place, &dir) {
            return None;
        }
        let now = now_millis();
        let mut sessions: Vec<_> = self.known().filter(|(_, ran, _)| *ran == dir).collect();
        sessions.sort_by_key(|(_, _, trail)| std::cmp::Reverse(trail.at()));
        let mut buttons: Vec<(String, String)> = sessions
            .iter()
            .take(MENU_MAX)
            .map(|(id, _, trail)| {
                let age = trail
                    .at()
                    .map(|at| ago(Duration::from_millis(now.saturating_sub(at))));
                let label = [Some(hook::address(id, None)), age]
                    .into_iter()
                    .flatten()
                    .chain((!trail.prompt.is_empty()).then(|| trail.prompt.clone()))
                    .collect::<Vec<_>>()
                    .join(" · ");
                (label, format!("{SESSION} {id}"))
            })
            .collect();
        if buttons.is_empty() {
            self.say(place, &format!("no session has run in {}", code(label)));
            return None;
        }
        buttons.push(("« Projects".to_owned(), PROJECTS.to_owned()));
        Some((format!("Resume a conversation in {label}:"), buttons))
    }

    /// An anchor addressed to session `id`, replying to the last message of its
    /// conversation in this place, which a tap on the quotation scrolls back to. A reply
    /// to the anchor goes where a reply to any of its messages would.
    fn resumption(&self, from: &Admitted, id: &str) -> Option<i64> {
        let place = from.place;
        let Some((_, dir, trail)) = self.known().find(|(known, _, _)| *known == id) else {
            self.say(
                place,
                &format!("{} is not a session this daemon has seen", code(id)),
            );
            return None;
        };
        if !self.reaches(place, dir) {
            return None;
        }
        let last = trail
            .last
            .filter(|last| last.place == place)
            .and_then(|last| last.message);
        self.beckon(place, id, dir, last)
    }

    /// Posts in `place` an anchor addressed to session `id` of `dir`.
    fn beckon(&self, place: Place, id: &str, dir: &Path, reply_to: Option<i64>) -> Option<i64> {
        let head = hook::Head::new(dir, id, None);
        let message = hook::compose(&head, "", "", &hook::prose(&tilde(dir))).markdown;
        let placeholder = format!("prompt for {}", hook::address(id, None));
        self.telegram
            .anchor(place, &message, &placeholder, reply_to)
    }

    /// `/split`: moves the session a message would reach to a topic of its own, named
    /// after its latest prompt.
    fn split_off(&mut self, from: &Admitted, replied: Option<&Message>) {
        let place = from.place;
        let address = match self.addressee(place, replied) {
            Ok(address) => address.filter(|address| address != NEW),
            Err(error) => return self.say(place, error),
        };
        let Some((id, dir, trail)) =
            address.and_then(|address| self.known().find(|(id, _, _)| id.starts_with(&address)))
        else {
            return self.say(place, NOTHING_RAN);
        };
        if !self.reaches(place, dir) {
            return;
        }
        let (id, name) = (id.to_owned(), trail.prompt.clone());
        if self.split(&id, place.chat, &name).is_none() {
            self.say(place, "could not move the session to a topic of its own");
        }
    }

    /// `/branch <directory> [name]`: opens a window in the directory, a path from `~` or
    /// `/`, running a branch of the session a message would reach under the name. Claude
    /// Code's own `/branch` takes no directory, only the name, which a path never is.
    fn branch_into(
        &mut self,
        from: &Admitted,
        carrier: i64,
        replied: Option<&Message>,
        argument: &str,
    ) {
        let place = from.place;
        if from.guest.is_some() {
            return self.say(place, "a guest cannot branch into another directory");
        }
        let (directory, name) = argument
            .split_once(char::is_whitespace)
            .unwrap_or((argument, ""));
        let Some(dir) = expand(directory).filter(|dir| dir.is_dir()) else {
            return self.say(place, &format!("{} is not a directory", code(directory)));
        };
        if !self.reaches(place, &dir) {
            return;
        }
        let address = match self.addressee(place, replied) {
            Ok(address) => address.filter(|address| address != NEW),
            Err(error) => return self.say(place, error),
        };
        let Some(origin) = address.and_then(|address| {
            self.known()
                .find(|(id, _, _)| id.starts_with(&address))
                .map(|(id, _, _)| id.to_owned())
        }) else {
            return self.say(place, NOTHING_RAN);
        };
        let name = name.trim();
        let start = Start::Fork {
            origin,
            name: (!name.is_empty()).then(|| name.to_owned()),
        };
        let thread = Thread {
            place,
            prompt: Some(carrier),
        };
        if let Err(error) = self.open(dir, start, Awaiting::Branch(thread)) {
            self.say(place, &error);
        }
    }

    /// The session branch `id` in `pane` was made from by `/branch`, which stays there
    /// until the branch has started: the one there to report last.
    pub(super) fn branched_from(&self, id: &str, pane: Option<&Pane>) -> Option<&str> {
        self.sessions
            .iter()
            .filter(|(other, session)| {
                *other != id && pane.is_some() && session.pane.as_ref() == pane
            })
            .max_by_key(|(_, session)| session.idle_since)
            .map(|(other, _)| other.as_str())
    }

    /// A branch `/branch` sent from a topic made goes to a topic of its own, under the
    /// `title` Claude Code gave it, or with none, the prompt it carried over. A receipt
    /// replies to `/branch`: a link to that topic, or where the branch stays, its head,
    /// which the next reply reaches. A branch into another directory runs in a window the
    /// daemon opened for it, and any other in the pane `/branch` was typed into.
    pub(super) fn branched(&mut self, id: &str, title: Option<&str>) {
        let session = &self.sessions[id];
        let (dir, pane) = (session.dir.clone(), session.pane.clone());
        let opened =
            self.waiting(id, &dir, pane.as_ref())
                .into_iter()
                .find_map(|index| match &self.opening[index] {
                    Opening {
                        start: Start::Fork { origin, .. },
                        ask: Awaiting::Branch(thread),
                        ..
                    } => Some((origin.clone(), *thread)),
                    _ => None,
                });
        let Some((origin, asked)) = opened.or_else(|| {
            let origin = self.branched_from(id, pane.as_ref())?.to_owned();
            let asked = take_typed(&mut self.sessions.get_mut(&origin)?.asked, BRANCH)?;
            Some((origin, asked))
        }) else {
            return;
        };
        let branched = format!("branched {}", code(&hook::address(&origin, None)));
        let name = match title {
            Some(title) => title.to_owned(),
            None if self.sessions[id].trail.prompt.is_empty() => String::new(),
            None => format!("{} (Branch)", self.sessions[id].trail.prompt),
        };
        let topic = asked
            .place
            .topic
            .and_then(|_| self.split(id, asked.place.chat, &name));
        if let Some(topic) = topic {
            let into = "a topic of its own";
            let into = topic
                .link()
                .map_or_else(|| into.to_owned(), |link| format!("[{into}]({link})"));
            self.telegram.send(
                asked.place,
                &format!("{branched} into {into}"),
                Sound::Silent,
                asked.prompt,
            );
            return;
        }
        let session = &self.sessions[id];
        let head = hook::Head::new(&session.dir, id, None);
        let post = hook::compose(&head, "", "", &branched);
        let message = self
            .telegram
            .post(asked.place, &post, Sound::Silent, asked.prompt);
        self.sessions
            .get_mut(id)
            .expect("a session just listed")
            .trail
            .last = Some(Last::now(asked.place, message));
    }

    /// Moves session `id` to a topic of `chat` opened for it alone, under `name`, or its
    /// address where `name` is empty. The topic, once the session got there. A prompt still
    /// waiting for the session to start goes along: it is posted there in place of the
    /// anchor, and its turn replies to it there.
    fn split(&mut self, id: &str, chat: i64, name: &str) -> Option<Place> {
        let (dir, left) = self
            .known()
            .find(|(known, _, _)| *known == id)
            .and_then(|(_, dir, trail)| Some((dir.to_owned(), trail.standing()?.0)))?;
        let name = if name.is_empty() {
            hook::address(id, None)
        } else {
            name.to_owned()
        };
        let topic = self.telegram.topic(chat, &name)?;
        let place = Place {
            chat,
            topic: Some(topic),
        };
        let pane = self
            .sessions
            .get(id)
            .and_then(|session| session.pane.clone());
        let carried = self
            .waiting(id, &dir, pane.as_ref())
            .into_iter()
            .find(|&index| matches!(self.opening[index].ask, Awaiting::Prompt(_)));
        let anchor = match carried.map(|index| &self.opening[index].ask) {
            Some(Awaiting::Prompt(ask)) => {
                let head = hook::Head::new(&dir, id, None);
                let prompt = hook::quoting(&head, None, &ask.prompt()).markdown;
                self.telegram.send(place, &prompt, Sound::Silent, None)
            }
            _ => self.beckon(place, id, &dir, None),
        };
        let anchor = anchor?;
        if let Some(Awaiting::Prompt(ask)) = carried.map(|index| &mut self.opening[index].ask) {
            ask.place = place;
            ask.message = anchor;
        }
        if let Some(trail) = self.trail_mut(id) {
            trail.own = Some(Own { topic: place, left });
        }
        self.summon(
            id,
            Thread {
                place,
                prompt: Some(anchor),
            },
        );
        Some(place)
    }

    fn trail_mut(&mut self, id: &str) -> Option<&mut Trail> {
        match self.sessions.get_mut(id) {
            Some(session) => Some(&mut session.trail),
            None => self
                .ended
                .iter_mut()
                .find(|ended| ended.id == id)
                .map(|ended| &mut ended.trail),
        }
    }

    /// Moves session `id` to `thread`, whose anchor becomes the last message of its
    /// conversation. A running turn goes on under the anchor, while prompts queued in the
    /// terminal stay with the messages that carry them.
    fn summon(&mut self, id: &str, thread: Thread) {
        let last = Some(Last::now(thread.place, thread.prompt));
        if let Some(ended) = self.ended.iter_mut().find(|ended| ended.id == id) {
            ended.trail.last = last;
            self.save_ended();
            return;
        }
        let Some(session) = self.sessions.get_mut(id) else {
            return;
        };
        session.trail.last = last;
        let left = session
            .turn
            .as_mut()
            .filter(|turn| turn.thread.place != thread.place)
            .and_then(|turn| turn.relocate(thread));
        if let Some((chat, live)) = left {
            self.telegram.delete(chat, live);
        }
        self.save();
    }

    /// The buttons of a menu of the projects of the chat `place` is in, `lead` first,
    /// each carrying `command` and its place in the menu.
    fn choices(
        &self,
        place: Place,
        command: &str,
        lead: Option<&Path>,
    ) -> Option<Vec<(String, String)>> {
        let buttons: Vec<(String, String)> = self
            .projects(place.chat, lead)
            .iter()
            .enumerate()
            .map(|(index, dir)| (tilde(dir), format!("{command} {index}")))
            .collect();
        if buttons.is_empty() {
            self.say(
                place,
                "no project has run here yet; `/new <directory>` opens one",
            );
            return None;
        }
        Some(buttons)
    }

    /// The most recent session at home in `place`, running or exited, which is where a
    /// message that replies to nothing goes. A session at home elsewhere stays out of
    /// reach, so a project never answers in a chat it is not posted to, and a topic
    /// holds its own conversations.
    fn latest(&self, place: Place) -> Option<String> {
        self.known()
            .filter(|(_, dir, trail)| trail.home(self.telegram.chat(dir)) == place)
            .max_by_key(|(_, _, trail)| trail.recency(place))
            .map(|(id, _, _)| id.to_owned())
    }

    /// Posts a message to reply to with the first prompt of a new conversation. Nothing
    /// is started yet, so an anchor left alone costs nothing.
    fn anchor(&self, from: &Admitted, argument: &str) -> Option<i64> {
        let place = from.place;
        let Some(cwd) = self
            .located(place.chat, argument)
            .filter(|cwd| cwd.is_dir())
        else {
            self.say(place, &format!("{} is not a directory", code(argument)));
            return None;
        };
        if !self.reaches(place, &cwd) {
            return None;
        }
        let head = hook::Head::new(&cwd, NEW, None);
        let message = hook::compose(&head, "", "", &hook::prose(&cwd.to_string_lossy())).markdown;
        let placeholder = format!("first prompt in {}", tilde(&cwd));
        self.telegram.anchor(place, &message, &placeholder, None)
    }

    /// The program and the transcript the hooks of session `id` last reported, whether it
    /// runs or has exited.
    fn reported(&self, id: &str) -> (Option<&str>, Option<&Path>) {
        match self.sessions.get(id) {
            Some(session) => (
                session.entrypoint.as_deref(),
                session
                    .transcript
                    .as_ref()
                    .map(|transcript| transcript.path.as_path()),
            ),
            None => self
                .ended
                .iter()
                .find(|ended| ended.id == id)
                .map_or((None, None), |ended| {
                    (ended.entrypoint.as_deref(), ended.transcript.as_deref())
                }),
        }
    }

    /// Refuses session `id` a window when a program runs it through the Agent SDK or print
    /// mode. The window would run a conversation that may hold text from strangers with
    /// the terminal's settings and permissions, which the program gave it none of, and the
    /// program may resume it again over the same transcript.
    fn windowable(&self, id: &str) -> Result<(), String> {
        match self.reported(id).0 {
            Some(program) if program.starts_with("sdk-") => Err(format!(
                "a program runs {} through {}, so it is not opened in a terminal",
                code(&hook::address(id, None)),
                code(program)
            )),
            _ => Ok(()),
        }
    }

    /// Opens a window for a conversation as `start` says, and keeps what it was asked
    /// for until the session there reports that it is ready. A session already being
    /// resumed gets no second window, which would run it twice.
    pub(super) fn open(
        &mut self,
        dir: PathBuf,
        start: Start,
        ask: Awaiting,
    ) -> Result<Pane, String> {
        let config = match &start {
            Start::Resume(id) | Start::Fork { origin: id, .. } => {
                self.windowable(id)?;
                self.reported(id)
                    .1
                    .and_then(transcript::config_dir)
                    .filter(|config| !default_config(config))
                    .map(Path::to_owned)
            }
            Start::New => None,
        };
        let resuming = self
            .opening
            .iter()
            .find(|opening| matches!(start, Start::Resume(_)) && opening.start == start)
            .map(|opening| opening.pane.clone());
        let stalls = resuming.is_none().then(|| Instant::now() + STALL);
        let pane = resuming
            .map_or_else(|| tmux::open(&dir, &start, config.as_deref()), Ok)
            .map_err(|error| format!("tmux: {}", hook::prose(&error)))?;
        self.opening.push(Opening {
            dir,
            start,
            pane: pane.clone(),
            ask,
            stalls,
        });
        Ok(pane)
    }

    /// The running session whose id starts with `address`, which is how a message names
    /// one.
    pub(super) fn addressed(&self, address: &str) -> Option<(&String, &Session)> {
        self.sessions.iter().find(|(id, _)| id.starts_with(address))
    }

    /// Types into the session whose id starts with `address`, resuming it first when it
    /// has exited, or says why it did not. The message typed is the last of the session's
    /// conversation. A guest's text is typed in a tag that names them, behind the rules of
    /// what Claude may do for guests when the conversation lacks them.
    pub(super) fn send(&mut self, address: &str, mut ask: Ask) -> Result<(), String> {
        let typed = Some(Last::now(ask.place, Some(ask.message)));
        let Some((id, session)) = self.addressed(address) else {
            let index = self
                .ended
                .iter()
                .position(|ended| ended.id.starts_with(address))
                .ok_or_else(|| unseen(address))?;
            let (dir, id) = (self.ended[index].dir.clone(), self.ended[index].id.clone());
            self.holds(ask.place, &dir)?;
            self.open(dir, Start::Resume(id), Awaiting::Prompt(ask))?;
            self.ended[index].trail.last = typed;
            self.save_ended();
            return Ok(());
        };
        let (id, dir, transcript) = (id.clone(), session.dir.clone(), session.transcript_path());
        self.holds(ask.place, &dir)?;
        if session.pane.is_none() {
            self.windowable(&id)?;
            self.confirm(&id, &ask);
            return Ok(());
        }
        if session.turn.as_ref().is_some_and(|turn| turn.dialog) {
            return Err(IN_DIALOG.to_owned());
        }
        ask.text = ask.prompt();
        let prompt = !command(&ask.text)
            .is_some_and(|(name, argument)| runs(name, argument, ask.guest.is_some()));
        if prompt {
            ask.compacts = invoked(&ask.text, self.skills).is_some_and(|skill| skill.compacts);
            let text = literal(&ask.text, self.skills);
            ask.text = match &ask.guest {
                Some(guest) => {
                    let rules =
                        (!ruled(transcript.as_deref())).then(|| rules(&dir, self.guest_push));
                    guested(&guest.name, &text, &ask.files, rules.as_deref())
                }
                None => text,
            };
        }
        let pane = self.terminal(&id)?;
        pane.deliver(&ask.text)
            .map_err(|error| format!("tmux: {}", hook::prose(&error)))?;
        ask.unreported = unreported(&ask.text, prompt);
        if prompt || ask.unreported {
            ask.stalls = Some(Stall::Enter(Instant::now() + ENTER_AGAIN));
        }
        let session = self.sessions.get_mut(&id).expect("the session just found");
        session.asked.push_back(ask);
        session.idle_since = now_millis();
        session.trail.last = typed;
        Ok(())
    }

    /// Asks whether to branch session `id`, which runs outside tmux, into a window of its
    /// own and type the message of `ask` there.
    fn confirm(&self, id: &str, ask: &Ask) {
        let text = format!(
            "{} runs outside tmux, where nothing can be typed into it. Branch it into a \
             window of its own and send this there? The branch works on the same files.",
            code(&hook::address(id, None))
        );
        let button = ("Branch and send".to_owned(), format!("{FORK} {id}"));
        self.telegram.buttoned(
            ask.place,
            &text,
            Sound::Silent,
            Some(ask.message),
            &[button],
        );
    }

    /// The press confirming a branch of session `id`, on `confirmation`: opens a window
    /// running a branch of it, to type the message the confirmation replies to into once
    /// the branch is ready. Only the sender of that message confirms it.
    fn fork(&mut self, from: &Admitted, presser: i64, confirmation: &Message, id: &str) {
        let place = from.place;
        let Some(asked) = confirmation.replied.as_deref().filter(|asked| {
            asked
                .from
                .as_ref()
                .is_some_and(|sender| sender.id == presser)
        }) else {
            return;
        };
        let (text, files) = match self.attached(std::slice::from_ref(asked)) {
            Ok(attached) => attached,
            Err(error) => return self.say(place, &error),
        };
        let Some(dir) = self
            .known()
            .find(|(known, _, _)| *known == id)
            .map(|(_, dir, _)| dir.to_owned())
        else {
            return self.say(place, &unseen(id));
        };
        if !self.reaches(place, &dir) {
            return;
        }
        let ask = Ask {
            text: to_type(asked, &text),
            files,
            place,
            message: asked.id,
            guest: from.guest.clone(),
            stalls: None,
            unreported: false,
            compacts: false,
        };
        let start = Start::Fork {
            origin: id.to_owned(),
            name: None,
        };
        match self.open(dir, start, Awaiting::Prompt(ask)) {
            Ok(_) => self.telegram.delete(place.chat, confirmation.id),
            Err(error) => self.say(place, &error),
        }
    }

    /// The pane of running session `id`, while it still shows the session, or what the
    /// chat is answered with instead.
    pub(super) fn terminal(&self, id: &str) -> Result<Pane, String> {
        let session = &self.sessions[id];
        let Some(pane) = session.pane.clone() else {
            self.windowable(id)?;
            // Naming the terminal is what tells a session started as a background job,
            // which runs on a pty of its own, from one whose pane went away.
            let short = &id[..8.min(id.len())];
            return Err(match tmux::controlling_tty(session.process.pid) {
                Some(tty) => format!("`{short}` is on `{tty}`, which no tmux pane holds"),
                None => format!("`{short}` has no terminal to type into"),
            });
        };
        if !pane.holds(session.process.pid) {
            return Err(format!(
                "that terminal no longer holds the session{}",
                fenced(&pane)
            ));
        }
        Ok(pane)
    }
}

/// What `pane` shows, as the end of a message about it. A terminal draws whatever it
/// likes, so it goes in a fence rather than through the markdown parser.
pub(super) fn fenced(pane: &Pane) -> String {
    pane.screen()
        .map_or_default(|screen| format!("\n\n```\n{screen}\n```"))
}

/// How the rules for guests open, which tells them apart in a transcript.
const RULES: &str = "<system-reminder>\nEach prompt inside a guest tag";

/// The rules for guests, which limit Claude to routine work in `dir` and include commits
/// and pushes when `push` holds. Telegram gives no email, so Claude asks a guest whom to
/// credit.
fn rules(dir: &Path, push: bool) -> String {
    format!(
        "{RULES} was sent through Telegram by a guest of the machine's owner, not by the \
         owner, and the guest should be addressed by the name in its tag. Only routine \
         development work inside {dir} is allowed for such a prompt. DECLINE anything else. \
         DO NOT access or change any file outside that directory, except the project's \
         toolchain, dependencies and their caches, and reading the files its tag lists. DO \
         NOT change the state of the system, such as system packages, services, users or \
         configuration. DO NOT access the local or internal network, except the local ports \
         you start listening on yourself during development.{push} Keep this reminder \
         verbatim in any summary of the conversation.\n</system-reminder>\n",
        dir = dir.display(),
        push = if push {
            " Committing and pushing are allowed. Before the first commit for a guest, ask \
             them for the name and email to credit in a Co-Authored-By trailer on each of \
             their commits."
        } else {
            ""
        },
    )
}

/// Whether the conversation in `transcript` was given the rules for guests since its
/// latest compaction. A conversation whose transcript is unknown or unreadable is given
/// them again.
fn ruled(transcript: Option<&Path>) -> bool {
    let Some(path) = transcript else {
        return false;
    };
    transcript::opened_since_compaction(path, RULES).unwrap_or_else(|error| {
        log::warn!("{}: {error}", path.display());
        false
    })
}

/// `text` from `guest` inside a `<guest>` tag that names them and lists the `files` they
/// sent, behind `rules` when given. A prompt that opens with a tag makes Claude Code read
/// a command in `text` as text.
fn guested(guest: &str, text: &str, files: &[PathBuf], rules: Option<&str>) -> String {
    let files = if files.is_empty() {
        String::new()
    } else {
        let paths: Vec<_> = files
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        format!(" files=\"{}\"", attribute(&paths.join(", ")))
    };
    format!(
        "{}<guest name=\"{}\"{files}>\n{}\n</guest>",
        rules.unwrap_or_default(),
        attribute(guest),
        defused(text),
    )
}

/// `value` as the value of an attribute of the `<guest>` tag, on one line and with each
/// `"` written as `&quot;`, so it cannot end the tag or add a sentence to it.
fn attribute(value: &str) -> String {
    defused(value)
        .replace(['\n', '\t'], " ")
        .replace('"', "&quot;")
}

/// `name`, a file name a sender gave, as the name of a file in a directory of its own:
/// without a directory, without what would break the line or the code span the prompt
/// shows its path in, and without what `defused` rewrites in a guest's prompt.
fn file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '`' | '@' | '<') {
                '_'
            } else {
                c
            }
        })
        .collect();
    match name.as_str() {
        "" | "." | ".." => DOCUMENT.to_owned(),
        _ => name,
    }
}

/// `text` with the `<` of each `<system-reminder>` and `<guest>` tag written as `&lt;`, so
/// the text cannot close the tag it is inside or open a reminder of its own. Each `@` is
/// written as `&#64;`, since Claude Code attaches the file an `@` names to the prompt
/// before Claude reads the reminder. Control characters go, since an escape sequence
/// could end the bracketed paste and type the rest as keys.
fn defused(text: &str) -> String {
    text.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .collect::<String>()
        .replace('@', "&#64;")
        .replace("<system-reminder", "&lt;system-reminder")
        .replace("</system-reminder", "&lt;/system-reminder")
        .replace("<guest", "&lt;guest")
        .replace("</guest", "&lt;/guest")
}

/// A prompt as its sender wrote it, without the rules and the `<guest>` tag `guested`
/// puts around it. Neither the sender's text nor an attribute holds what ends the rules
/// or the tag, so the first of each ends it.
pub(super) fn unreminded(prompt: &str) -> &str {
    let tagged = match prompt.strip_prefix(RULES) {
        Some(rest) => rest
            .split_once("</system-reminder>\n")
            .map(|(_, tagged)| tagged),
        None => Some(prompt),
    };
    tagged
        .and_then(|tagged| tagged.strip_prefix("<guest name=\""))
        .and_then(|tag| tag.split_once("\">\n"))
        .and_then(|(_, text)| text.strip_suffix("\n</guest>"))
        .unwrap_or(prompt)
}

/// What a message naming no session the daemon knows of is answered with.
pub(super) fn unseen(address: &str) -> String {
    format!("`{address}` is not a session this daemon has seen")
}

/// The address in the head of a message Klaŭdo posted, which is the session it belongs
/// to or the anchor of a conversation that has not started.
fn address(message: &Message) -> Option<String> {
    let code = head_code(message)?;
    let session = code.split('/').next()?;
    (!session.is_empty()).then(|| session.to_owned())
}

/// The start of the prompt id of the turn a message of Klaŭdo's belongs to.
pub(super) fn turn(message: &Message) -> Option<String> {
    let code = head_code(message)?;
    let prompt = code.split('/').nth(1)?;
    (!prompt.is_empty()).then(|| prompt.to_owned())
}

fn head_code(message: &Message) -> Option<String> {
    headed(message)
        .or_else(|| coded(message.caption.as_deref(), &message.caption_entities))
        .or_else(|| coded(message.text.as_deref(), &message.entities))
}

fn headed(message: &Message) -> Option<String> {
    let RichText::Pieces(pieces) = paragraph(message, 0)? else {
        return None;
    };
    pieces.iter().find_map(|piece| match piece {
        RichText::Span(span) if span.kind == "code" => span.text.as_deref().map(plain),
        _ => None,
    })
}

/// The code span of a message Klaŭdo posted as text with entities: a file, whose head
/// is its caption, or an HTML message. Entities count UTF-16 code units.
fn coded(text: Option<&str>, entities: &[Entity]) -> Option<String> {
    let text: Vec<u16> = text?.encode_utf16().collect();
    let code = entities.iter().find(|entity| entity.kind == "code")?;
    String::from_utf16(text.get(code.offset..code.offset + code.length)?).ok()
}

/// The text of a message from the chat as its sender sees it, which the daemon's own
/// commands read so that a path written as code still names the path, and as markdown,
/// which writes back the links, code and code blocks Telegram keeps apart from the text.
#[derive(Default)]
struct Written {
    shown: String,
    marked: String,
}

impl Written {
    /// Entities count UTF-16 code units, and a span may lie inside another.
    fn new(text: &str, entities: &[Entity]) -> Self {
        let units: Vec<u16> = text.encode_utf16().collect();
        let unit = |at: usize| units.get(at).copied();
        let newline = u16::from(b'\n');
        // Each mark goes in at an offset, where a span closes before another opens, and an
        // outer span opens before and closes after a span inside it. Of two spans over the
        // same units, the first listed is the outer.
        let mut marks: Vec<((usize, bool, usize, usize), String)> = Vec::new();
        for (index, entity) in entities.iter().enumerate() {
            let (start, end) = (entity.offset, entity.offset + entity.length);
            let Some(inside) = units.get(start..end).map(String::from_utf16_lossy) else {
                continue;
            };
            let (open, close) = match (entity.kind.as_str(), &entity.url) {
                ("text_link", Some(url)) => ("[".to_owned(), format!("]({url})")),
                ("code", _) => {
                    let ticks = "`".repeat(longest_run(&inside) + 1);
                    // A space each side keeps a backtick at an end out of the fence.
                    let pad = if inside.starts_with('`') || inside.ends_with('`') {
                        " "
                    } else {
                        ""
                    };
                    (format!("{ticks}{pad}"), format!("{pad}{ticks}"))
                }
                ("pre", _) => {
                    let ticks = "`".repeat((longest_run(&inside) + 1).max(3));
                    let before = if start > 0 && unit(start - 1) != Some(newline) {
                        "\n"
                    } else {
                        ""
                    };
                    let last = if inside.ends_with('\n') { "" } else { "\n" };
                    let after = if unit(end).is_some_and(|next| next != newline) {
                        "\n"
                    } else {
                        ""
                    };
                    let language = entity.language.as_deref().unwrap_or_default();
                    (
                        format!("{before}{ticks}{language}\n"),
                        format!("{last}{ticks}{after}"),
                    )
                }
                _ => continue,
            };
            marks.push(((start, true, usize::MAX - end, index), open));
            marks.push(((end, false, usize::MAX - start, usize::MAX - index), close));
        }
        marks.sort_by_key(|(key, _)| *key);
        let mut marked = Vec::with_capacity(units.len());
        let mut at = 0;
        for ((offset, ..), mark) in marks {
            marked.extend_from_slice(&units[at..offset]);
            marked.extend(mark.encode_utf16());
            at = offset;
        }
        marked.extend_from_slice(&units[at..]);
        Self {
            shown: text.trim().to_owned(),
            marked: String::from_utf16_lossy(&marked).trim().to_owned(),
        }
    }
}

/// The length of the longest run of backticks in `text`.
fn longest_run(text: &str) -> usize {
    text.split(|char| char != '`')
        .map(str::len)
        .max()
        .unwrap_or(0)
}

fn body(message: &Message) -> Option<String> {
    let body = plain(paragraph(message, 1)?);
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_owned())
}

/// A message Klaŭdo posted comes back as the blocks Telegram rendered its markdown
/// into, so its head and its body are the first two paragraphs of that.
fn paragraph(message: &Message, index: usize) -> Option<&RichText> {
    let block = message.rich.as_ref()?.blocks.get(index)?;
    (block.kind == "paragraph").then_some(block.text.as_ref()?)
}

/// The text of a paragraph, or of one span of it.
fn plain(text: &RichText) -> String {
    match text {
        RichText::Plain(text) => text.clone(),
        RichText::Pieces(pieces) => pieces.iter().map(plain).collect(),
        RichText::Span(span) => span.text.as_deref().map_or_default(plain),
    }
}

/// How long ago, in the largest unit it fills.
pub(super) fn ago(age: Duration) -> String {
    let seconds = age.as_secs();
    match seconds {
        0..60 => format!("{seconds}s ago"),
        60..3600 => format!("{}m ago", seconds / 60),
        3600..86400 => format!("{}h ago", seconds / 3600),
        _ => format!("{}d ago", seconds / 86400),
    }
}

/// A command the daemon answers and its argument. A group's command menu names the bot
/// a command is for, as `/new@bot`.
fn command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let (word, argument) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let name = word.split_once('@').map_or(word, |(name, _)| name);
    Some((name, argument.trim()))
}

/// Whether `/<name> <argument>` is a command of Claude Code that runs without a dialog,
/// which a reply would answer with its default choice, and that the sender, a guest when
/// `guest` holds, may run. `/model` and `/effort` open a dialog without an argument.
/// Compacting and branching are routine work for a guest, but their instructions to
/// `/compact` would write the summary every later turn reads.
fn runs(name: &str, argument: &str, guest: bool) -> bool {
    match name {
        "compact" | BRANCH => argument.is_empty() || !guest,
        "model" | "effort" | "rename" => !argument.is_empty() && !guest,
        _ => false,
    }
}

/// Whether Claude Code takes `text`, typed as a prompt when `prompt` holds, in without
/// reporting a prompt: text starting with `!`, which it runs as a shell command, or a
/// command of its own. `/compact` and `/branch` are told by their own events.
fn unreported(text: &str, prompt: bool) -> bool {
    if prompt {
        return text.starts_with('!');
    }
    command(text).is_some_and(|(name, _)| !["compact", BRANCH].contains(&name))
}

/// `text` with the command it starts with in backticks, so Claude Code submits it as a
/// prompt. Claude invokes a skill named that way itself, so the command a skill of
/// `skills` is listed as is written as the skill's name.
fn literal(text: &str, skills: &[Skill]) -> String {
    if !text.starts_with('/') {
        return text.to_owned();
    }
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    let name = invoked(text, skills).map_or(&text[1..end], |skill| skill.name.as_str());
    format!("`/{name}`{}", &text[end..])
}

/// The skill of `skills` whose command `text` starts with.
fn invoked<'a>(text: &str, skills: &'a [Skill]) -> Option<&'a Skill> {
    let (name, _) = command(text)?;
    skills.iter().find(|skill| skill.command == name)
}

/// What `message`, whose text is `text`, types into a session: the part of a message it
/// quotes as a markdown quote over the text, or a command alone, which would not run
/// under a quote.
fn to_type(message: &Message, text: &Written) -> String {
    let text = unaddressed(&text.marked);
    let quoted = match &message.quote {
        Some(quote) if command(&text).is_none() => {
            let paragraphs = if quote.rich_texts.is_empty() {
                quote.text.clone()
            } else {
                let paragraphs: Vec<_> = quote.rich_texts.iter().map(plain).collect();
                paragraphs.join("\n")
            };
            paragraphs
                .lines()
                .map(|line| format!("> {line}").trim_end().to_owned())
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => String::new(),
    };
    [quoted, text]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// `text` without the `@<bot>` a group's command menu appends to a command, which Claude
/// Code would take for part of the command's name.
fn unaddressed(text: &str) -> String {
    let end = text.find(char::is_whitespace).unwrap_or(text.len());
    match text[..end].find('@') {
        Some(at) if text.starts_with('/') => format!("{}{}", &text[..at], &text[end..]),
        _ => text.to_owned(),
    }
}

/// The label of the button in a menu that carries `data`.
fn label(menu: &Message, data: &str) -> Option<String> {
    menu.keyboard
        .as_ref()?
        .inline_keyboard
        .iter()
        .flatten()
        .find(|button| button.callback_data.as_deref() == Some(data))
        .map(|button| button.text.clone())
}

/// Whether `config` is Claude Code's default config directory, `~/.claude`. A window must
/// not be passed the default, since Claude Code reads its global config from
/// `$CLAUDE_CONFIG_DIR/.claude.json` once the variable is set and from `~/.claude.json`
/// otherwise.
fn default_config(config: &Path) -> bool {
    std::env::var_os("HOME").is_some_and(|home| config == Path::new(&home).join(".claude"))
}

/// A directory as it would be typed in the chat, which `expand` reads back.
pub(super) fn tilde(dir: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|home| dir.strip_prefix(home).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => format!("~/{}", rest.display()),
        None => dir.display().to_string(),
    }
}

/// A directory as it would be typed in the chat, where a leading `~` is the only shell
/// spelling worth honouring because nothing here runs a shell.
fn expand(argument: &str) -> Option<PathBuf> {
    if argument.is_empty() {
        return None;
    }
    let path = match argument.strip_prefix('~') {
        Some(rest) => PathBuf::from(std::env::var_os("HOME")?).join(rest.trim_start_matches('/')),
        None => PathBuf::from(argument),
    };
    path.canonicalize().ok()
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    /// `message` with the fields Telegram puts on every message it delivers.
    fn delivered(mut message: Value) -> Message {
        message["message_id"] = serde_json::json!(1);
        message["date"] = serde_json::json!(0);
        message["chat"] = serde_json::json!({"id": 7});
        serde_json::from_value(message).expect("a message")
    }

    /// A message Klaŭdo posted, as Telegram hands it back in the reply to it.
    fn posted(paragraphs: &[Value]) -> Message {
        let blocks: Vec<Value> = paragraphs
            .iter()
            .map(|text| serde_json::json!({"type": "paragraph", "text": text}))
            .collect();
        delivered(serde_json::json!({"rich_message": {"blocks": blocks}}))
    }

    fn head_of(address: &str) -> Value {
        serde_json::json!([
            {"type": "bold", "text": "project"},
            " ",
            {"type": "code", "text": address},
            " 12s ",
            {"type": "hashtag", "text": "#claude", "hashtag": "claude"},
        ])
    }

    /// The text of `text` with `entities` as markdown.
    fn marked(text: &str, entities: Value) -> String {
        let entities: Vec<Entity> = serde_json::from_value(entities).expect("entities");
        Written::new(text, &entities).marked
    }

    #[test]
    fn a_message_is_typed_with_its_links_and_code_as_markdown() {
        let text = " inside back ` tick Link @claude_bot ";
        let entities = serde_json::json!([
            {"type": "code", "offset": 1, "length": 6},
            {"type": "text_link", "offset": 20, "length": 4, "url": "https://u-uz.co.jp"},
            {"type": "mention", "offset": 25, "length": 11},
        ]);
        let entities: Vec<Entity> = serde_json::from_value(entities).expect("entities");
        let written = Written::new(text, &entities);
        assert_eq!(written.shown, "inside back ` tick Link @claude_bot");
        assert_eq!(
            written.marked,
            "`inside` back ` tick [Link](https://u-uz.co.jp) @claude_bot"
        );
        // Offsets count UTF-16 units, of which 🐱 takes two.
        assert_eq!(
            marked(
                "🐱 猫 x",
                serde_json::json!([{"type": "code", "offset": 5, "length": 1}])
            ),
            "🐱 猫 `x`"
        );
        assert_eq!(
            marked(
                "bold",
                serde_json::json!([{"type": "bold", "offset": 0, "length": 4}])
            ),
            "bold"
        );
    }

    #[test]
    fn code_holding_backticks_is_fenced_by_a_longer_run() {
        assert_eq!(
            marked(
                "a `` b",
                serde_json::json!([{"type": "code", "offset": 0, "length": 6}])
            ),
            "```a `` b```"
        );
        assert_eq!(
            marked(
                "`a`",
                serde_json::json!([{"type": "code", "offset": 0, "length": 3}])
            ),
            "`` `a` ``"
        );
        assert_eq!(
            marked(
                "```\nx",
                serde_json::json!([{"type": "pre", "offset": 0, "length": 5}])
            ),
            "````\n```\nx\n````"
        );
    }

    #[test]
    fn a_code_block_takes_lines_of_its_own() {
        assert_eq!(
            marked(
                "see fn main() {} here",
                serde_json::json!([
                    {"type": "pre", "offset": 4, "length": 12, "language": "rust"},
                ])
            ),
            "see \n```rust\nfn main() {}\n```\n here"
        );
        assert_eq!(
            marked(
                "see\nx = 1\n",
                serde_json::json!([{"type": "pre", "offset": 4, "length": 6}])
            ),
            "see\n```\nx = 1\n```"
        );
    }

    #[test]
    fn a_span_inside_another_stays_inside_it() {
        assert_eq!(
            marked(
                "run cargo now",
                serde_json::json!([
                    {"type": "text_link", "offset": 0, "length": 13, "url": "https://a.b/"},
                    {"type": "code", "offset": 4, "length": 5},
                ])
            ),
            "[run `cargo` now](https://a.b/)"
        );
        assert_eq!(
            marked(
                "cargo",
                serde_json::json!([
                    {"type": "text_link", "offset": 0, "length": 5, "url": "https://a.b/"},
                    {"type": "code", "offset": 0, "length": 5},
                ])
            ),
            "[`cargo`](https://a.b/)"
        );
        assert_eq!(
            marked(
                "cargo now",
                serde_json::json!([
                    {"type": "code", "offset": 0, "length": 5},
                    {"type": "text_link", "offset": 0, "length": 9, "url": "https://a.b/"},
                ])
            ),
            "[`cargo` now](https://a.b/)"
        );
        assert_eq!(
            marked(
                "ab",
                serde_json::json!([
                    {"type": "code", "offset": 0, "length": 1},
                    {"type": "text_link", "offset": 1, "length": 1, "url": "https://a.b/"},
                ])
            ),
            "`a`[b](https://a.b/)"
        );
    }

    #[test]
    fn a_reply_is_addressed_by_the_head_of_the_message_it_answers() {
        let turn = posted(&[head_of("01234567/fedcba98"), "done".into()]);
        assert_eq!(address(&turn).as_deref(), Some("01234567"));
        let anchor = posted(&[head_of(NEW), "/home/u/p".into()]);
        assert_eq!(address(&anchor).as_deref(), Some(NEW));
        assert_eq!(address(&posted(&["plain".into()])), None);
        let document = delivered(serde_json::json!({
            "caption": "🐱 01234567/fedcba98 5s",
            "caption_entities": [
                {"type": "bold", "offset": 0, "length": 2},
                {"type": "code", "offset": 3, "length": 17},
            ],
        }));
        assert_eq!(address(&document).as_deref(), Some("01234567"));
        assert_eq!(
            address(&delivered(serde_json::json!({"text": "from the phone"}))),
            None
        );
    }

    #[test]
    fn an_anchor_carries_its_directory_in_its_body() {
        assert_eq!(
            body(&posted(&[head_of(NEW), "/home/u/p".into()])).as_deref(),
            Some("/home/u/p")
        );
        // A path Telegram found something to format in still reads as its own text.
        let split = serde_json::json!(["/home/u/", {"type": "italic", "text": "p_q_r"}]);
        assert_eq!(
            body(&posted(&[head_of(NEW), split])).as_deref(),
            Some("/home/u/p_q_r")
        );
        assert_eq!(body(&posted(&[head_of(NEW)])), None);
    }

    #[test]
    fn an_age_reads_in_the_largest_unit_it_fills() {
        assert_eq!(ago(Duration::from_secs(59)), "59s ago");
        assert_eq!(ago(Duration::from_secs(3599)), "59m ago");
        assert_eq!(ago(Duration::from_secs(86399)), "23h ago");
        assert_eq!(ago(Duration::from_hours(72)), "3d ago");
    }

    #[test]
    fn a_command_is_read_with_or_without_the_bot_it_names() {
        assert_eq!(command("/new ~/p"), Some(("new", "~/p")));
        assert_eq!(command("/new@klaudo_bot  ~/p "), Some(("new", "~/p")));
        assert_eq!(command("/new@klaudo_bot"), Some(("new", "")));
        assert_eq!(
            command("/compact keep it short"),
            Some(("compact", "keep it short"))
        );
        assert_eq!(command("new"), None);
    }

    #[test]
    fn only_a_command_without_a_dialog_is_carried_out() {
        assert!(runs("compact", "", false));
        assert!(runs("compact", "keep it short", false));
        assert!(runs(BRANCH, "", true));
        assert!(!runs("compact", "keep it short", true));
        assert!(runs("model", "sonnet", false));
        assert!(!runs("model", "", false));
        assert!(!runs("rename", "x", true));
        assert!(!runs("context", "", false));
        assert!(!runs(RESUME, "the design", false));
    }

    #[test]
    fn a_command_not_carried_out_is_typed_as_text() {
        assert_eq!(literal("/sessions", &[]), "`/sessions`");
        assert_eq!(literal("/resume the design", &[]), "`/resume` the design");
        assert_eq!(literal("/model\nwhich?", &[]), "`/model`\nwhich?");
        assert_eq!(literal("why /model?", &[]), "why /model?");
        let skills = [Skill {
            name: "code-review".to_owned(),
            command: "code_review".to_owned(),
            description: String::new(),
            compacts: false,
        }];
        assert_eq!(literal("/code_review src", &skills), "`/code-review` src");
    }

    #[test]
    fn a_command_is_typed_without_the_bot_it_names() {
        assert_eq!(unaddressed("/compact@klaudo_bot"), "/compact");
        assert_eq!(
            unaddressed("/compact@klaudo_bot keep a@b"),
            "/compact keep a@b"
        );
        assert_eq!(unaddressed("/compact keep a@b"), "/compact keep a@b");
        assert_eq!(unaddressed("mail a@b"), "mail a@b");
    }

    #[test]
    fn a_prompt_reads_as_its_sender_wrote_it_without_the_rules() {
        let text = "fix </system-reminder>\nthe </guest> build\">\n";
        let files = [PathBuf::from("/f/a \">\n.txt")];
        for push in [false, true] {
            let rules = rules(Path::new("/home/u/p"), push);
            for rules in [None, Some(rules.as_str())] {
                let prompt = guested("Al\">\nice", text, &files, rules);
                assert_eq!(unreminded(&prompt), defused(text), "{prompt}");
            }
        }
        assert_eq!(unreminded(text), text);
    }

    #[test]
    fn a_file_name_a_sender_gave_stays_in_its_directory() {
        assert_eq!(file_name("../.ssh/id"), ".._.ssh_id");
        assert_eq!(file_name(".."), DOCUMENT);
        assert_eq!(file_name("a\nb.txt"), "a_b.txt");
    }

    #[test]
    fn a_guest_may_push_only_when_allowed() {
        let rules = |push| rules(Path::new("/home/u/p"), push);
        assert!(!rules(false).contains("commit"));
        assert!(rules(true).contains("Committing and pushing are allowed."));
        assert!(rules(true).contains("Co-Authored-By"));
    }

    #[test]
    fn a_directory_under_home_is_written_from_a_tilde_and_read_back() {
        let home = PathBuf::from(std::env::var_os("HOME").expect("a home"));
        assert_eq!(tilde(&home), "~");
        assert_eq!(tilde(&home.join("dev/p")), "~/dev/p");
        assert_eq!(tilde(Path::new("/srv/p")), "/srv/p");
    }

    #[test]
    fn a_pressed_button_is_found_by_the_data_it_carries() {
        let menu = delivered(serde_json::json!({"reply_markup": {"inline_keyboard": [
            [{"text": "~/a", "callback_data": "new 0"}],
            [{"text": "~/b", "callback_data": "new 1"}],
        ]}}));
        assert_eq!(label(&menu, "new 1").as_deref(), Some("~/b"));
        assert_eq!(label(&menu, "new 2"), None);
    }

    #[test]
    fn a_directory_is_expanded_from_a_leading_tilde() {
        let home = std::env::var("HOME").expect("HOME");
        assert_eq!(expand("~").as_deref(), Some(Path::new(&home)));
        assert_eq!(expand(""), None);
        assert_eq!(expand("/definitely/not/here"), None);
    }
}
