use std::io::Write;
use std::path::Path;
use std::process::{Child, Stdio};

use serde_json::json;

use crate::common::{
    Call, GRACE, GROUP, GUEST, OWNER, collect, configure, daemon, delivered, from_session, gated,
    guested, person, prepare, project, replying_to, terminal, wait_for, within,
};

/// `/stop` sends the session a message reaches Escape while it runs a turn, and the turn
/// ends once its transcript shows it interrupted, keeping what it said. Until then a
/// second `/stop` sends nothing, and one the transcript never answers is reported. Each
/// `/stop` is marked, the second one included.
#[test]
fn a_turn_stopped_from_the_chat_ends_once_its_transcript_says_so() {
    let (temporary, calls, chat) = prepare("stop");
    let root = temporary.path();
    let daemon = daemon(root);
    let interruption = json!({
        "type": "user",
        "message": {"role": "user", "content": [{"type": "text", "text": "[Request interrupted by user for tool use]"}]},
    });
    // An interruption of an earlier turn is in the transcript already.
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, format!("{interruption}\n")).expect("the transcript");
    let mut session = talking(root, &transcript, &[]);

    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let live = made.last().expect("the message showing the turn").clone();
    assert_eq!(live.body["reply_markup"], json!(null));
    let stop = || chat.says(live.chat.expect("the chat"), OWNER, "/stop");
    let log = root.join("tmux.log");
    let escapes = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("send-keys -t %1 Escape")
            .count()
    };
    stop();
    stop();
    let made = collect(&calls, |call| {
        call.markdown == "the turn did not stop within 5s of Escape"
    });
    let marked = |made: &[Call]| {
        made.iter()
            .filter(|call| call.label == "setMessageReaction")
            .count()
    };
    assert_eq!(marked(&made), 2);
    assert_eq!(
        escapes(),
        1,
        "a press while the first was unanswered sent Escape"
    );
    assert_eq!(
        made.last().expect("the report").reply,
        replying_to(live.reply["message_id"].as_i64().expect("the prompt"))
    );

    stop();
    wait_for(|| escapes() == 2, "the second press sent no Escape");
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .expect("the transcript");
    writeln!(file, "{interruption}").expect("the interruption");
    let made = collect(&calls, |call| call.markdown.ends_with("\n\nInterrupted"));
    assert_eq!(marked(&made), 1);
    let made: Vec<_> = made
        .into_iter()
        .filter(|call| call.label != "setMessageReaction")
        .collect();
    let [sealed, answer] = &made[..] else {
        panic!(
            "the turn ended with {:?}",
            made.iter().map(|call| &call.label).collect::<Vec<_>>()
        );
    };
    // What the turn said stays in the message that showed it.
    assert_eq!(sealed.label, "editMessageText");
    assert_eq!(sealed.target, Some(live.id));
    assert!(
        sealed.markdown.ends_with("\n\ncounting"),
        "{:?}",
        sealed.markdown
    );
    assert_eq!(sealed.body["reply_markup"], json!(null));
    assert_eq!(answer.label, "sendRichMessage silent");
    assert!(
        answer
            .markdown
            .starts_with("**project** `01234567/aaaaaaaa`"),
        "{:?}",
        answer.markdown
    );
    assert!(
        answer.markdown.contains("#interrupted"),
        "{:?}",
        answer.markdown
    );
    assert_eq!(answer.reply, live.reply);

    stop();
    collect(&calls, |call| {
        call.markdown == "no turn is running in that conversation"
    });
    assert_eq!(escapes(), 2);
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// `/stop` sends Escape to a session that runs a compaction and no turn, and the
/// compaction is cancelled once Escape puts `/compact` back in the input box, which the
/// daemon then clears, since the next message typed there would go in behind it. The
/// notice of the compaction then says it was cancelled. Until then a second `/stop` sends
/// nothing, and one the input box never answers is reported, as is one while the screen
/// shows no input box to tell by.
#[test]
fn a_compaction_stopped_from_the_chat_is_cancelled_once_its_command_is_back() {
    let (temporary, calls, chat) = prepare("stop-compaction");
    let root = temporary.path();
    let daemon = daemon(root);
    let screen = |input: &str| {
        std::fs::write(
            root.join("screen"),
            format!("❯ {input}\n{}\n", "─".repeat(20)),
        )
        .expect("the screen");
    };
    screen("");
    let transcript = root.join("transcript.jsonl");
    let compacting = [json!({"hook_event_name": "PreCompact", "trigger": "manual"})];
    let mut session = reporting(root, &transcript, &compacting, &[]);
    let made = collect(&calls, |call| {
        call.markdown.ends_with("Compacting the conversation…")
    });
    let notice = made.last().expect("the notice").clone();
    let stop = || chat.says(notice.chat.expect("the chat"), OWNER, "/stop");
    let log = root.join("tmux.log");
    let pressed = |key: &str| {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches(&format!("send-keys -t %1 {key}\n"))
            .count()
    };

    std::fs::write(root.join("screen"), "✻ Compacting conversation…\n").expect("the screen");
    stop();
    stop();
    collect(&calls, |call| {
        call.markdown == "the compaction did not stop within 5s of Escape"
    });
    assert_eq!(pressed("Escape"), 1);
    assert_eq!(pressed("C-u"), 0);

    stop();
    wait_for(|| pressed("Escape") == 2, "the second press sent no Escape");
    screen("/compact  <optional custom summarization instructions>");
    let made = collect(&calls, |call| call.label == "editMessageText");
    let cancelled = made
        .iter()
        .find(|call| call.label == "editMessageText")
        .expect("the rewritten notice");
    assert_eq!(cancelled.target, Some(notice.id));
    assert!(
        cancelled.markdown.ends_with("#compact\n\nCancelled"),
        "{:?}",
        cancelled.markdown
    );
    assert_eq!(pressed("C-u"), 1);

    stop();
    collect(&calls, |call| {
        call.markdown == "no turn is running in that conversation"
    });
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// `/background` sends the session a message reaches Ctrl+B while it runs a turn, and
/// marks the message once the key is sent.
#[test]
fn a_shell_command_is_moved_into_the_background_from_the_chat() {
    let (temporary, calls, chat) = prepare("background");
    let root = temporary.path();
    let daemon = daemon(root);
    let presses = || {
        std::fs::read_to_string(root.join("tmux.log"))
            .unwrap_or_default()
            .matches("send-keys -t %1 C-b")
            .count()
    };

    chat.says(OWNER, OWNER, "/background");
    collect(&calls, |call| {
        call.markdown == "no turn is running in that conversation"
    });

    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let mut session = talking(root, &transcript, &[]);
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let live = made.last().expect("the message showing the turn").clone();
    chat.says(live.chat.expect("the chat"), OWNER, "/background");
    let made = collect(&calls, |call| call.label == "setMessageReaction");
    let reaction = made.last().expect("the reaction");
    assert_eq!((reaction.chat, reaction.target), (live.chat, Some(9000)));
    assert_eq!(presses(), 1);
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// Text typed as a prompt that Claude Code has not reported within 5 seconds, as when it
/// went in behind a draft in the input box, is answered once with the terminal's screen
/// and a button that attaches to it, with no Enter pressed again into a box opening with
/// the draft. A prompt reported in time is answered with neither.
#[test]
fn a_prompt_claude_code_never_reports_shows_the_terminal() {
    let (temporary, calls, chat) = prepare("unreported");
    let root = temporary.path();
    configure(root, &json!({"attach_command": "/bin/true"}));
    std::fs::write(root.join("screen"), "❯ a draftunreported\n").expect("the screen");
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let mut session = talking(
        root,
        &transcript,
        &[json!({"hook_event_name": "UserPromptSubmit", "prompt": "reported"})],
    );
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let place = made.last().expect("the message showing the turn").chat;
    let place = place.expect("the chat");
    let typed = || std::fs::read_to_string(root.join("typed")).unwrap_or_default();

    chat.says(place, OWNER, "reported");
    wait_for(|| typed() == "reported", "the prompt was never typed");
    std::fs::write(root.join("go-0"), "").expect("the gate");
    collect(&calls, |call| call.label == "setMessageReaction");
    chat.says(place, OWNER, "unreported");
    let made = collect(&calls, |call| call.markdown.contains("not taken"));
    let shown: Vec<_> = made
        .iter()
        .filter(|call| call.markdown.contains("not taken"))
        .collect();
    let [shown] = shown[..] else {
        panic!("the terminal was shown {} times", shown.len());
    };
    assert_eq!(
        shown.markdown,
        "Claude Code has not taken this in within 5s\n\n```\n❯ a draftunreported\n```"
    );
    assert_eq!(shown.reply, replying_to(9000));
    assert_eq!(
        shown.body["reply_markup"],
        json!({"inline_keyboard": [[{"text": "Attach", "callback_data": "attach %1"}]]})
    );
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    let entered = log
        .lines()
        .filter(|line| *line == "send-keys -t %1 Enter")
        .count();
    assert_eq!(
        entered, 2,
        "a box opening with other text has Enter pressed again: {log}"
    );
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// A command Claude Code carries out itself and a shell command report no prompt, so each
/// is marked taken in once the input box no longer holds it, even after a prompt typed
/// behind it is reported. One the box keeps is answered with the terminal's screen.
#[test]
fn a_command_is_marked_once_the_input_box_lets_it_go() {
    let (temporary, calls, chat) = prepare("taken");
    let root = temporary.path();
    let screen = root.join("screen");
    std::fs::write(&screen, "❯ Press up to edit queued messages\n").expect("the screen");
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let mut session = talking(
        root,
        &transcript,
        &[json!({"hook_event_name": "UserPromptSubmit", "prompt": "next"})],
    );
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let place = made.last().expect("the message showing the turn").chat;
    let place = place.expect("the chat");
    let typed = || std::fs::read_to_string(root.join("typed")).unwrap_or_default();
    let marks = |count: usize| {
        let marked = std::cell::Cell::new(0);
        let made = collect(&calls, |call| {
            if call.label == "setMessageReaction" {
                marked.set(marked.get() + 1);
            }
            marked.get() == count
        });
        assert!(made.iter().all(|call| !call.markdown.contains("not taken")));
        made
    };

    for text in ["/model sonnet", "!sleep 10"] {
        chat.says(place, OWNER, text);
        let made = marks(1);
        let reaction = made.last().expect("the reaction");
        assert_eq!((reaction.chat, reaction.target), (Some(place), Some(9000)));
    }

    chat.says(place, OWNER, "/rename stars");
    chat.says(place, OWNER, "next");
    wait_for(|| typed().ends_with("next"), "the prompt was never typed");
    std::fs::write(root.join("go-0"), "").expect("the gate");
    marks(2);

    std::fs::write(&screen, "❯ /effort high\n").expect("the screen");
    chat.says(place, OWNER, "/effort high");
    let made = collect(&calls, |call| call.markdown.contains("not taken"));
    assert!(made.iter().all(|call| call.label != "setMessageReaction"));
    assert_eq!(
        made.last().expect("the screen").markdown,
        "Claude Code has not taken this in within 5s\n\n```\n❯ /effort high\n```"
    );
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// Text Claude Code leaves in the input box past the Enter after it has Enter pressed
/// again, once, and the chat is shown the terminal if that leaves it unreported too.
#[test]
fn a_prompt_left_in_the_input_box_is_entered_again() {
    let (temporary, calls, chat) = prepare("left");
    let root = temporary.path();
    std::fs::write(root.join("screen"), "❯ earlier\nanswer\n❯ left behind\n").expect("the screen");
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let mut session = talking(root, &transcript, &[]);
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let place = made.last().expect("the message showing the turn").chat;
    let place = place.expect("the chat");

    chat.says(place, OWNER, "left behind");
    collect(&calls, |call| call.markdown.contains("not taken"));
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    let entered = log
        .lines()
        .filter(|line| *line == "send-keys -t %1 Enter")
        .count();
    assert_eq!(entered, 2, "{log}");
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// The Enter after a reply would answer a dialog with its default choice, which approves
/// a tool call, so a session waiting on one is typed nothing until it reports again. The
/// chat is shown the end of the terminal's screen in place of Claude Code's own words,
/// with a button that attaches to it. A notification that only reports leaves the
/// session open to replies.
#[test]
fn a_session_waiting_on_a_dialog_is_typed_nothing() {
    let (temporary, calls, chat) = prepare("dialog");
    let root = temporary.path();
    configure(root, &json!({"attach_command": "/bin/true"}));
    let scrolled = (0..20)
        .map(|line| format!("earlier {line}\n"))
        .collect::<Vec<_>>()
        .concat();
    std::fs::write(
        root.join("screen"),
        format!("{scrolled}────────\n Do you want to proceed?\n ❯ 1. Yes\n   2. No\n"),
    )
    .expect("the screen");
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let mut session = talking(
        root,
        &transcript,
        &[
            json!({"hook_event_name": "Notification", "notification_type": "quota_auto_resume_fired",
                "message": "resuming"}),
            json!({"hook_event_name": "Notification", "notification_type": "permission_prompt",
                "message": "Claude needs your permission to use Bash"}),
            json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
                "tool_input": {"command": "true"}}),
        ],
    );
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let place = made.last().expect("the message showing the turn").chat;
    let reply = |text: &str| chat.says(place.expect("the chat"), OWNER, text);
    let go = |index: usize| std::fs::write(root.join(format!("go-{index}")), "").expect("a gate");
    let log = root.join("tmux.log");
    let entered = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("Enter")
            .count()
    };

    go(0);
    collect(&calls, |call| call.markdown.contains("resuming"));
    reply("carry on");
    wait_for(
        || entered() == 1,
        "a reply after a quota notice was not typed",
    );

    go(1);
    let made = collect(&calls, |call| call.markdown.contains("waiting on a dialog"));
    let notice = made.last().expect("the notification");
    let shown = (7..20)
        .map(|line| format!("earlier {line}\n"))
        .collect::<Vec<_>>()
        .concat();
    assert!(
        notice.markdown.ends_with(&format!(
            "waiting on a dialog in the terminal\n\n```\n{shown} Do you want to proceed?\n \
             ❯ 1. Yes\n   2. No\n```"
        )),
        "{}",
        notice.markdown
    );
    assert_eq!(notice.label, "sendRichMessage ring");
    assert_eq!(
        notice.body["reply_markup"],
        json!({"inline_keyboard": [[{"text": "Attach", "callback_data": "attach %1"}]]})
    );
    reply("hi");
    collect(&calls, |call| call.markdown.contains("waits on a dialog"));
    assert_eq!(entered(), 1, "a reply was typed into the dialog");

    go(2);
    std::thread::sleep(GRACE);
    reply("and then");
    wait_for(
        || entered() == 2,
        "a reply after the dialog was answered was not typed",
    );
    let _ = session.kill();
    let _ = session.wait();
    drop(daemon);
}

/// Files sent in the chat are saved and typed as a line each under the caption, an
/// album's files as one prompt, and a guest's prompt allows reading the files it sent.
#[test]
fn files_sent_in_the_chat_are_typed_as_their_paths() {
    let (temporary, _calls, chat) = prepare("files");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let daemon = guested(root, pid);
    let typed_file = root.join("typed");
    let typed = || std::fs::read_to_string(&typed_file).unwrap_or_default();
    let server = root.join("server");
    std::fs::create_dir(&server).expect("the server's directory");
    let file = |name: &str, content: &str| {
        let path = server.join(name);
        std::fs::write(&path, content).expect("a file on the server");
        path.display().to_string()
    };
    let sent = |parts: &[serde_json::Value]| {
        for part in parts {
            let mut message = json!({
                "chat": {"id": GROUP},
                "reply_to_message": delivered(from_session("01234567"), GROUP),
            });
            message
                .as_object_mut()
                .expect("a message")
                .extend(part.as_object().expect("a part").clone());
            chat.push(message);
        }
    };
    let kept = root.join("state/klaudo/files");

    let small = file("small", "a thumbnail");
    let large = file("large", "the photo");
    let notes = file("notes", "the notes");
    sent(&[
        json!({"from": person(OWNER), "media_group_id": "1", "caption": "what are these",
            "photo": [{"file_id": small, "file_unique_id": "s"},
                      {"file_id": large, "file_unique_id": "p"}]}),
        json!({"from": person(OWNER), "media_group_id": "1",
            "document": {"file_id": notes, "file_unique_id": "n", "file_name": "a`b@c<d.txt"}}),
    ]);
    let photo = kept.join("p/photo.jpg");
    let document = kept.join("n/a_b_c_d.txt");
    let prompt = format!(
        "what are these\n`{}`\n`{}`",
        photo.display(),
        document.display()
    );
    wait_for(|| !typed().is_empty(), "the album was never typed");
    assert_eq!(typed(), prompt);
    assert_eq!(
        std::fs::read_to_string(&photo).expect("the photo"),
        "the photo"
    );
    assert_eq!(
        std::fs::read_to_string(&document).expect("the notes"),
        "the notes"
    );

    let shot = file("shot", "a screenshot");
    sent(&[json!({"from": person(GUEST),
        "photo": [{"file_id": shot, "file_unique_id": "g"}]})]);
    let path = kept.join("g/photo.jpg").display().to_string();
    wait_for(
        || typed().len() > prompt.len(),
        "the guest's photo was never typed",
    );
    let guested = &typed()[prompt.len()..];
    assert!(
        guested.ends_with(&format!(
            "<guest name=\"Alice &quot;Al&quot; Liddell\" files=\"{path}\">\n`{path}`\n</guest>"
        )),
        "{guested}"
    );
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A reply quoting part of a message is typed under the quoted part, written as a
/// markdown quote, so the session sees which words the reply answers. A quote of a rich
/// message, as every turn's is, carries the quoted part as rich text, one per paragraph.
/// A command quoting a message is typed alone, so that it still runs.
#[test]
fn a_quoted_reply_is_typed_under_its_quote() {
    let (temporary, _calls, chat) = prepare("quoted");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let daemon = guested(root, pid);
    let typed = || std::fs::read_to_string(root.join("typed")).unwrap_or_default();
    let quoting = |text: &str, quote: serde_json::Value| {
        chat.push(json!({
            "chat": {"id": GROUP},
            "from": person(OWNER),
            "text": text,
            "reply_to_message": delivered(from_session("01234567"), GROUP),
            "quote": quote,
        }));
    };
    let mut prompt = String::new();
    let mut expect = |text: &str| {
        let before = prompt.len();
        prompt.push_str(text);
        wait_for(|| typed().len() > before, "the message was never typed");
        assert_eq!(typed(), prompt);
    };

    quoting(
        "why",
        json!({"text": "the first line\n\nthe third line", "position": 0}),
    );
    expect("> the first line\n>\n> the third line\n\nwhy");
    quoting(
        "how",
        json!({"text": "", "position": 3, "is_manual": true, "rich_texts": [
            ["the ", {"type": "bold", "text": "first"}, " paragraph"],
            "the second",
        ]}),
    );
    expect("> the first paragraph\n> the second\n\nhow");
    quoting("/compact", json!({"text": "the first line", "position": 0}));
    expect("/compact");
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A session in pane `%1` whose hooks report from inside the pane that it submitted a
/// prompt whose transcript is at `transcript` and began answering, as `reporting` runs it.
fn talking(root: &Path, transcript: &Path, later: &[serde_json::Value]) -> Child {
    let opening = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "count the stars"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "counting"}),
    ];
    reporting(root, transcript, &opening, later)
}

/// A session in pane `%1`, the shell `script` runs on a terminal of its own, which the
/// panes of the recording tmux show. Its hooks report `opening` from inside the pane, as
/// events of a turn whose transcript is at `transcript`, and it stays running for half a
/// minute. It reports each of `later` as `gated` runs them.
fn reporting(
    root: &Path,
    transcript: &Path,
    opening: &[serde_json::Value],
    later: &[serde_json::Value],
) -> Child {
    let event = |event: &serde_json::Value| {
        let mut event = event.clone();
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        event["prompt_id"] = json!("aaaaaaaa-1111");
        event["transcript_path"] = json!(transcript);
        event
    };
    let opened = opening
        .iter()
        .enumerate()
        .map(|(index, opening)| {
            let name = format!("opening-{index}.json");
            std::fs::write(root.join(&name), event(opening).to_string()).expect("an event");
            format!("\"$KLAUDO\" < {name}; ")
        })
        .collect::<Vec<_>>()
        .concat();
    let later: Vec<_> = later.iter().map(event).collect();
    let gated = gated(root, &later);
    let run = format!("tty > tty; {opened}{gated}exec sleep 30");
    within(root, "script")
        .args(["-qc", &run, "/dev/null"])
        .env("KLAUDO", env!("CARGO_BIN_EXE_klaudo"))
        .env("SHELL", "/bin/sh")
        .env("TMUX", format!("{},1,0", root.join("tmux.sock").display()))
        .env("TMUX_PANE", "%1")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("a session on a terminal")
}
