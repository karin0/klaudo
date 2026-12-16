//! Delivering text to a session's terminal. `send-keys` reaches the input box of the
//! TUI, so what arrives is a prompt the user typed rather than a message from a peer.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::process::stat;

/// The tmux session that holds the windows the daemon opens for sessions started
/// from the chat, so one `tmux attach -t klaudo` reaches all of them.
const OWNED_SESSION: &str = "klaudo";
/// Named rather than the default buffer, so a paste the daemon issues cannot consume
/// what the user copied.
const BUFFER: &str = "klaudo";
/// The kernel registers all 2^20 pseudo-terminals under this one major, so a minor is
/// the number under `/dev/pts`.
const PTS_MAJOR: u32 = 136;
/// Claude Code folds a paste of four lines or of about 800 UTF-16 units into a
/// `[Pasted text #N]` placeholder and submits it wrapped as content the user did not
/// write, so a message goes in pieces below both, which each stay typed text.
/// How many lines of a pane's screen a message about it shows, which hold a dialog of
/// Claude Code.
const SCREEN_LINES: usize = 16;

const PIECE_NEWLINES: usize = 2;
const PIECE_UNITS: usize = 700;

/// Where a session's terminal is. `$TMUX` names the server, `$TMUX_PANE` the pane, and
/// a hook inherits both from the session it reports for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pane {
    pub server: String,
    pub id: String,
}

impl Pane {
    /// The socket path is the first field of `$TMUX`, which is what addresses a server
    /// started under any `-L` or `-S` name.
    pub fn new(tmux: &str, pane: &str) -> Self {
        let server = tmux.split(',').next().unwrap_or(tmux).to_owned();
        Self {
            server,
            id: pane.to_owned(),
        }
    }

    fn tmux(&self) -> Command {
        let mut command = Command::new("tmux");
        command.arg("-S").arg(&self.server);
        command
    }

    fn display(&self, format: &str) -> Option<String> {
        let output = self
            .tmux()
            .args(["display-message", "-p", "-t", &self.id, format])
            .output()
            .ok()?;
        let shown = String::from_utf8(output.stdout).ok()?.trim().to_owned();
        (output.status.success() && !shown.is_empty()).then_some(shown)
    }

    /// The terminal this pane is showing, which is what ties it to a process.
    fn tty(&self) -> Option<String> {
        self.display("#{pane_tty}")
    }

    /// True for a pane in one of the windows `open` makes.
    pub fn owned(&self) -> bool {
        self.display("#{session_name}").as_deref() == Some(OWNED_SESSION)
    }

    pub fn close(&self) -> Result<(), String> {
        run(self.tmux().args(["kill-pane", "-t", &self.id]))
    }

    /// False once the pane has closed, as a window does when its command exits.
    pub fn open(&self) -> bool {
        self.tty().is_some()
    }

    /// True for a pane whose command exited while `remain-on-exit` kept it open.
    pub fn dead(&self) -> bool {
        self.display("#{pane_dead}").as_deref() == Some("1")
    }

    /// Lets the pane close once its command exits, which a window `open` makes keeps
    /// open until its session starts.
    pub fn close_on_exit(&self) -> Result<(), String> {
        run(self
            .tmux()
            .args(["set-option", "-p", "-t", &self.id, "remain-on-exit", "off"]))
    }

    /// True while this pane is still showing the session that claimed it. A session
    /// that exited leaves its pane to a shell, where the same text would run as a
    /// command, so this is checked before every delivery.
    pub fn holds(&self, pid: u32) -> bool {
        controlling_tty(pid).is_some_and(|tty| self.tty() == Some(tty))
    }

    /// Text arrives through a paste buffer, so newlines reach the input box as newlines
    /// and nothing in the message needs escaping. The Enter that follows submits it.
    pub fn deliver(&self, text: &str) -> Result<(), String> {
        // A pane in copy mode, which a wheel tick alone enters wherever the mouse is
        // on, takes the paste into the input box and gives the Enter to the mode's own
        // key table, where it ends the mode and submits nothing. Leaving the mode is a
        // no-op on a pane that is in none.
        run(self.tmux().args(["copy-mode", "-q", "-t", &self.id]))?;
        // Claude Code takes an Enter right after a backslash as a newline in the
        // backslash's place, and trims the space that keeps them apart off the prompt.
        let spacer = text.ends_with('\\').then_some(" ");
        for piece in pieces(text).into_iter().chain(spacer) {
            self.paste(piece)?;
        }
        run(self.tmux().args(["send-keys", "-t", &self.id, "Enter"]))
    }

    /// Enter submits what the input box holds.
    pub fn enter(&self) -> Result<(), String> {
        self.press("Enter")
    }

    /// Escape interrupts the turn a session is running.
    pub fn interrupt(&self) -> Result<(), String> {
        self.press("Escape")
    }

    /// Ctrl+U deletes what the input box holds up to the cursor, which is the end of a
    /// line Claude Code put back there.
    pub fn clear(&self) -> Result<(), String> {
        self.press("C-u")
    }

    /// Ctrl+B moves the Bash call a turn is running into the background, and does nothing
    /// while no such call runs. A person in tmux presses it twice, since tmux takes the
    /// first as its prefix, but `send-keys` bypasses tmux's key bindings.
    pub fn background(&self) -> Result<(), String> {
        self.press("C-b")
    }

    /// Copy mode would take the key for its own key table, so the mode is left first, as
    /// for a delivery.
    fn press(&self, key: &str) -> Result<(), String> {
        run(self.tmux().args(["copy-mode", "-q", "-t", &self.id]))?;
        run(self.tmux().args(["send-keys", "-t", &self.id, key]))
    }

    fn paste(&self, text: &str) -> Result<(), String> {
        let mut load = self
            .tmux()
            .args(["load-buffer", "-b", BUFFER, "-"])
            .stdin(Stdio::piped())
            .spawn()
            .map_err(|error| format!("load-buffer: {error}"))?;
        load.stdin
            .take()
            .expect("piped")
            .write_all(text.as_bytes())
            .map_err(|error| format!("load-buffer: {error}"))?;
        let loaded = load
            .wait()
            .map_err(|error| format!("load-buffer: {error}"))?;
        if !loaded.success() {
            return Err(format!("load-buffer exited {loaded}"));
        }
        run(self
            .tmux()
            .args(["paste-buffer", "-b", BUFFER, "-t", &self.id, "-p", "-d"]))
    }

    /// Whether the input box holds `text` and nothing else.
    pub fn drafts(&self, text: &str) -> bool {
        self.shown().is_some_and(|screen| drafted(&screen, text))
    }

    /// Whether the input box holds `text`, alone or behind a draft, or cannot be read.
    pub fn keeps(&self, text: &str) -> bool {
        self.shown().is_none_or(|screen| held(&screen, text))
    }

    /// Whether the input box is seen holding `text`, alone or behind a draft.
    pub fn boxes(&self, text: &str) -> bool {
        self.shown()
            .and_then(|screen| boxed(&screen))
            .is_some_and(|shown| shown.contains(&solid(text)))
    }

    fn shown(&self) -> Option<String> {
        let output = self
            .tmux()
            .args(["capture-pane", "-p", "-t", &self.id])
            .output()
            .ok()?;
        Some(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The last lines of text the pane is showing, for reporting a session that stopped
    /// where the daemon cannot type, such as the dialog that asks whether a folder is
    /// trusted. A rule drawn across the terminal wraps into several lines on a phone, so
    /// only a line holding a letter or a digit is kept.
    pub fn screen(&self) -> Option<String> {
        let output = self
            .tmux()
            .args(["capture-pane", "-p", "-S", "-40", "-t", &self.id])
            .output()
            .ok()?;
        let screen = String::from_utf8_lossy(&output.stdout);
        let kept: Vec<&str> = screen
            .lines()
            .filter(|line| line.chars().any(char::is_alphanumeric))
            .collect();
        let shown = &kept[kept.len().saturating_sub(SCREEN_LINES)..];
        (!shown.is_empty()).then(|| shown.join("\n"))
    }
}

/// The session a window opens: a new one, the session an id names, or a branch of
/// that session under the name given, which leaves the session itself to whatever runs it.
#[derive(Clone, PartialEq, Eq)]
pub enum Start {
    New,
    Resume(String),
    Fork {
        origin: String,
        name: Option<String>,
    },
}

/// Opens a window running a session in `cwd` as `start` says, and returns its pane. That
/// session's own `SessionStart` says it is ready to type into, so nothing here waits for
/// it. `config` is the Claude Code config directory to run it in, which the environment
/// of the tmux server leaves to the default.
pub fn open(cwd: &Path, start: &Start, config: Option<&Path>) -> Result<Pane, String> {
    let exact = format!("={OWNED_SESSION}");
    // `new-session -A` attaches to a session already there even with `-d`, and this
    // process has no terminal to attach with, so the first window opens the session.
    let present = Command::new("tmux")
        .args(["has-session", "-t", &exact])
        .output()
        .is_ok_and(|output| output.status.success());
    let mut command = Command::new("tmux");
    if present {
        command.args(["new-window", "-t", &format!("{exact}:")]);
    } else {
        command.args(["new-session", "-d", "-s", OWNED_SESSION]);
    }
    if let Some(config) = config {
        let mut variable = OsString::from("CLAUDE_CONFIG_DIR=");
        variable.push(config);
        command.arg("-e").arg(variable);
    }
    let directory = cwd.to_str().ok_or("cwd is not utf-8")?;
    let name = cwd
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("claude");
    // tmux runs a command given as one argument through its `default-shell`, whose
    // startup files put the user's directories on `PATH`, and execs one given as several.
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let resume = |id: &str| format!("claude --resume {}", quote(id));
    let claude = match start {
        Start::New => "claude".to_owned(),
        Start::Resume(id) => resume(id),
        Start::Fork { origin, name: None } => format!("{} --fork-session", resume(origin)),
        Start::Fork {
            origin,
            name: Some(name),
        } => format!("{} --fork-session --name {}", resume(origin), quote(name)),
    };
    let output = command
        .args(["-P", "-F", "#{pane_id} #{socket_path}"])
        .args(["-c", directory, "-n", name, &claude])
        // A command that exits before its session starts leaves the reason on the
        // screen, which the chat is shown. Set in the same command list, the option
        // takes effect before the new pane's exit can be handled. Without a target it
        // would go to the pane `$TMUX_PANE` names after `new-session -d`, while the
        // session's current pane is the new one either way.
        .args([
            ";",
            "set-option",
            "-p",
            "-t",
            &format!("{exact}:"),
            "remain-on-exit",
            "on",
        ])
        .output()
        .map_err(|error| format!("tmux: {error}"))?;
    let printed = String::from_utf8_lossy(&output.stdout);
    match printed.trim_end().split_once(' ') {
        Some((pane, server)) if output.status.success() => Ok(Pane::new(server, pane)),
        _ => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
    }
}

/// The characters other than whitespace in the input box on `screen`. Claude Code draws
/// the box from a line opening with `❯` to the rule under it, and the same mark before
/// each prompt the screen shows above it, so the box opens at the last line holding one.
/// The box wraps lines, indents the ones after its first and leaves out blank ones, so
/// only those characters are compared. Claude Code empties the box once it takes the text
/// in, even while a turn runs, and shows a hint there in place of text it queues.
fn boxed(screen: &str) -> Option<String> {
    let lines: Vec<&str> = screen.lines().collect();
    let start = lines.iter().rposition(|line| line.starts_with('❯'))?;
    let shown = lines[start..]
        .iter()
        .take_while(|line| !line.starts_with('─'))
        .flat_map(|line| line.chars())
        .skip(1)
        .filter(|c| !c.is_whitespace())
        .collect();
    Some(shown)
}

fn solid(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Whether the input box on `screen` holds `text` and nothing else.
fn drafted(screen: &str, text: &str) -> bool {
    boxed(screen).is_some_and(|shown| !shown.is_empty() && shown == solid(text))
}

/// Whether the input box on `screen` holds `text`, or `screen` shows no box to tell by.
fn held(screen: &str, text: &str) -> bool {
    boxed(screen).is_none_or(|shown| shown.contains(&solid(text)))
}

fn pieces(text: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    let (mut start, mut newlines, mut units) = (0, 0, 0);
    for (index, char) in text.char_indices() {
        let newline = usize::from(char == '\n');
        if newlines + newline > PIECE_NEWLINES || units + char.len_utf16() > PIECE_UNITS {
            pieces.push(&text[start..index]);
            (start, newlines, units) = (index, 0, 0);
        }
        newlines += newline;
        units += char.len_utf16();
    }
    if start < text.len() {
        pieces.push(&text[start..]);
    }
    pieces
}

fn run(command: &mut Command) -> Result<(), String> {
    let output = command
        .output()
        .map_err(|error| format!("{}: {error}", command.get_program().display()))?;
    if output.status.success() {
        return Ok(());
    }
    Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
}

/// Field 7 of `/proc/<pid>/stat` is the controlling terminal, encoded as a device
/// number.
pub fn controlling_tty(pid: u32) -> Option<String> {
    pts(stat(&pid.to_string())?.get(4)?.parse().ok()?)
}

/// True while a process has `pid` as its parent, field 4 of its `/proc/<pid>/stat`.
pub fn has_children(pid: u32) -> bool {
    let parent = pid.to_string();
    std::fs::read_dir("/proc")
        .expect("/proc")
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.bytes()
                .all(|b| b.is_ascii_digit())
                .then(|| stat(&name))?
        })
        .any(|fields| fields.get(1) == Some(&parent))
}

/// A tmux pane is always a pseudo-terminal, so any other terminal names none.
fn pts(device: libc::dev_t) -> Option<String> {
    (libc::major(device) == PTS_MAJOR).then(|| format!("/dev/pts/{}", libc::minor(device)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pane_takes_its_server_from_the_first_field_of_tmux() {
        let pane = Pane::new("/tmp/tmux-1000/klaudoprobe,153856,0", "%0");
        assert_eq!(pane.server, "/tmp/tmux-1000/klaudoprobe");
        assert_eq!(pane.id, "%0");
    }

    #[test]
    fn this_process_reports_the_terminal_it_was_started_from() {
        let own = controlling_tty(std::process::id());
        assert!(
            own.as_ref().is_none_or(|tty| tty.starts_with("/dev/pts/")),
            "controlling terminal reads {own:?}"
        );
    }

    #[test]
    fn a_device_number_decodes_past_the_first_256_terminals() {
        // The encoding `/proc` uses: the minor's low byte, the major, then the minor's
        // remaining bits.
        let encode =
            |major: u64, minor: u64| (minor & 0xff) | (major << 8) | ((minor & !0xff) << 12);
        assert_eq!(pts(encode(136, 5)).as_deref(), Some("/dev/pts/5"));
        assert_eq!(pts(encode(136, 300)).as_deref(), Some("/dev/pts/300"));
        // The first virtual console.
        assert_eq!(pts(encode(4, 1)), None);
    }

    #[test]
    fn the_input_box_holds_the_text_alone() {
        let screen = |box_lines: &str| {
            format!("❯ fix the build\n● Fixed.\n────\n{box_lines}\n────\n  ⏵⏵ bypass\n")
        };
        let text = "fix the build\n\nand the tests";
        assert!(drafted(
            &screen("❯ fix the\n  build\n  and the tests"),
            text
        ));
        assert!(!drafted(&screen("❯\u{a0}"), text), "an empty box");
        assert!(!drafted(&screen("❯ f"), text), "a draft of the start");
        assert!(!drafted(
            &screen("❯ a draftfix the build\n  and the tests"),
            text
        ));
        assert!(!drafted("● Fixed.\n", text), "no box");
    }

    #[test]
    fn the_input_box_holds_the_text_until_claude_code_takes_it_in() {
        let screen = |box_lines: &str| format!("❯ /model sonnet\n────\n{box_lines}\n────\n");
        let text = "/model sonnet";
        assert!(held(&screen("❯ /model sonnet"), text));
        assert!(
            held(&screen("❯ a draft/model sonnet"), text),
            "behind a draft"
        );
        assert!(!held(&screen("❯\u{a0}"), text), "an empty box");
        assert!(
            !held(&screen("❯ Press up to edit queued messages"), text),
            "queued"
        );
        assert!(held("● Fixed.\n", text), "no box");
    }

    #[test]
    fn a_message_goes_in_pieces_short_enough_to_stay_typed() {
        let text = format!("one\ntwo\nthree\nfour\n{}", "猫".repeat(PIECE_UNITS + 1));
        let cut = pieces(&text);
        assert_eq!(cut.concat(), text);
        assert_eq!(cut[0], "one\ntwo\nthree");
        assert_eq!(cut.len(), 3);
        assert!(cut.iter().all(|piece| {
            piece.matches('\n').count() <= PIECE_NEWLINES
                && piece.encode_utf16().count() <= PIECE_UNITS
        }));
        assert_eq!(pieces(""), Vec::<&str>::new());
    }

    #[test]
    fn a_pane_that_names_no_server_refuses_to_hold_anything() {
        let pane = Pane::new("/nonexistent/tmux-socket", "%0");
        assert!(!pane.holds(std::process::id()));
    }

    /// The line a pane running `sh` reads once `deliver` types `text` into it, which says
    /// the Enter submitted rather than only that the text arrived. The pane starts in copy
    /// mode, as a reader scrolling back leaves it.
    fn read_back(name: &str, text: &str) -> String {
        let socket =
            std::env::temp_dir().join(format!("klaudo-test-{}-{name}", std::process::id()));
        let tmux = |args: &[&str]| {
            let output = Command::new("tmux")
                .arg("-S")
                .arg(&socket)
                .args(args)
                .output()
                .expect("tmux runs");
            assert!(output.status.success(), "tmux {args:?}: {output:?}");
            String::from_utf8(output.stdout)
                .expect("utf-8")
                .trim()
                .to_owned()
        };
        tmux(&[
            "new-session",
            "-d",
            "-s",
            "probe",
            "sh",
            "-c",
            "IFS= read -r line; printf 'read[%s]\\n' \"$line\"; sleep 30",
        ]);
        let id = tmux(&["display-message", "-p", "-t", "probe", "#{pane_id}"]);
        tmux(&["copy-mode", "-t", "probe"]);
        let pane = Pane::new(&socket.to_string_lossy(), &id);

        let delivered = pane.deliver(text);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut read = None;
        while read.is_none() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            read = pane.screen().and_then(|screen| {
                let (_, rest) = screen.split_once("read[")?;
                Some(rest.rsplit_once(']')?.0.to_owned())
            });
        }
        tmux(&["kill-server"]);
        delivered.expect("delivered");
        read.expect("the pane read a line")
    }

    #[test]
    fn a_reply_submits_in_a_pane_the_reader_left_in_copy_mode() {
        assert_eq!(read_back("copy-mode", "scrolled away"), "scrolled away");
    }

    #[test]
    fn a_space_keeps_a_trailing_backslash_from_the_enter() {
        assert_eq!(read_back("backslash", "a path\\"), "a path\\ ");
    }
}
