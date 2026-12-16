use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::common::{
    Call, GRACE, GROUP, GUEST, OWNER, collect, configure, daemon, delivered, from_session, hook,
    hook_in_pane, in_topic_77, klaudo, now, person, prepare, project, report, reporting_terminal,
    run_daemon, seed_state, started, terminal, wait_for, within,
};

/// A reply to a `/new` anchor removes the reply box the anchor opened, once the window
/// of its session opens, so the next message typed reaches that session.
#[test]
fn a_reply_to_a_new_anchor_closes_its_reply_box() {
    let (temporary, calls, chat) = prepare("new-unanchor");
    let root = temporary.path();
    let daemon = daemon(root);
    let dir = project(root).display().to_string();

    chat.replies(
        GROUP,
        OWNER,
        "hello",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "new"}]},
            {"type": "paragraph", "text": dir},
        ]}}),
    );
    let made = collect(&calls, |call| {
        call.body["reply_markup"]["remove_keyboard"] == json!(true)
    });
    let removal = made.last().expect("the removal");
    assert_eq!(removal.chat, Some(GROUP));
    assert_eq!(
        removal.markdown.replace('\\', ""),
        format!("opening a session in `{dir}`")
    );
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    assert!(log.contains("new-session"), "{log}");
    drop(daemon);
}

/// A reply to a session that has exited, whether its process is gone or it reported its
/// end, opens a window resuming it in the directory it ran in, and a second reply before
/// that session starts waits for the same window.
#[test]
fn a_reply_to_a_session_that_exited_resumes_it() {
    let (temporary, calls, chat) = prepare("resume");
    let root = temporary.path();
    let daemon = daemon(root);

    // The hook's parent is the session, and this shell exits once the hook has.
    let mut passing = within(root, "sh");
    passing.args(["-c", "\"$0\"; true", env!("CARGO_BIN_EXE_klaudo")]);
    report(
        passing,
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "0123456789abcdef",
            "cwd": root,
        }),
    );
    // The shell has exited, and a reply looks for the session only when it arrives.
    // This one's process is the test itself, which outlives it.
    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [
            {"type": "bold", "text": "project"}, " ", {"type": "code", "text": "01234567/89abcdef"},
        ]},
    ]}});
    chat.replies(OWNER, OWNER, "pick it up", &replied);
    chat.replies(OWNER, OWNER, "and then", &replied);
    chat.replies(
        OWNER,
        OWNER,
        "and that",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    chat.replies(
        OWNER,
        OWNER,
        "and this",
        &json!({"caption": "project 77777777", "caption_entities": [
            {"type": "code", "offset": 8, "length": 8},
        ]}),
    );

    let made = collect(&calls, |call| call.chat == Some(OWNER));
    let said: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| call.markdown.as_str())
        .collect();
    assert_eq!(said, ["`77777777` is not a session this daemon has seen"]);
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("tmux was called");
    let windows: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("new-"))
        .collect();
    let window = |opening: &str, id: &str| {
        format!(
            "{opening} -P -F #{{pane_id}} #{{socket_path}} -c {} -n {} claude --resume '{id}' ; set-option -p -t =klaudo: remain-on-exit on",
            root.display(),
            root.file_name().expect("a name").display()
        )
    };
    // The first window opens the session, which a later one joins.
    assert_eq!(
        windows,
        [
            window("new-session -d -s klaudo", "0123456789abcdef"),
            window("new-window -t =klaudo:", "fedcba9876543210"),
        ]
    );
    // Each window's command is one argument, which tmux runs through its shell.
    let commands = std::fs::read_to_string(root.join("commands")).expect("windows were opened");
    assert_eq!(
        commands.lines().collect::<Vec<_>>(),
        [
            "claude --resume '0123456789abcdef'",
            "claude --resume 'fedcba9876543210'",
        ]
    );

    // The resumed session starts outside tmux, so each reply it takes is answered with
    // why it could not be typed.
    hook(
        root,
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "0123456789abcdef",
            "cwd": root,
        }),
    );
    let made = collect(&calls, |call| call.markdown.starts_with("`01234567` "));
    let taken = made
        .iter()
        .filter(|call| call.markdown.starts_with("`01234567` "))
        .count();
    assert_eq!(taken, 2, "both replies wait for the resumed session");
    drop(daemon);
}

/// A session whose transcript is in a Claude Code config directory other than the default
/// `~/.claude`, as `CLAUDE_CONFIG_DIR` sets, is resumed in that directory, and one in the
/// default is resumed without the variable, since setting it would move Claude Code's
/// global config into `~/.claude`.
#[test]
fn a_session_resumes_in_the_config_directory_of_its_transcript() {
    let (temporary, _calls, chat) = prepare("config");
    let root = temporary.path();
    let mut command = klaudo(root);
    command.env("HOME", root);
    let daemon = run_daemon(root, command);

    let (own, default) = ("0123456789abcdef", "fedcba9876543210");
    for (id, config) in [(own, ".work-claude"), (default, ".claude")] {
        let transcript = root
            .join(config)
            .join("projects/-project")
            .join(format!("{id}.jsonl"));
        for event in ["SessionStart", "SessionEnd"] {
            hook(
                root,
                &json!({
                    "hook_event_name": event,
                    "session_id": id,
                    "cwd": root,
                    "transcript_path": transcript,
                }),
            );
        }
    }
    for id in [own, default] {
        chat.replies(
            OWNER,
            OWNER,
            "carry on",
            &json!({"rich_message": {"blocks": [
                {"type": "paragraph", "text": [{"type": "code", "text": &id[..8]}]},
            ]}}),
        );
    }

    let log = root.join("tmux.log");
    let windows = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter(|line| line.starts_with("new-"))
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    wait_for(|| windows().len() == 2, "both sessions were resumed");
    let window = |opening: &str, id: &str| {
        format!(
            "{opening} -P -F #{{pane_id}} #{{socket_path}} -c {} -n {} claude --resume '{id}' ; set-option -p -t =klaudo: remain-on-exit on",
            root.display(),
            root.file_name().expect("a name").display()
        )
    };
    assert_eq!(
        windows(),
        [
            window(
                &format!(
                    "new-session -d -s klaudo -e CLAUDE_CONFIG_DIR={}",
                    root.join(".work-claude").display()
                ),
                own
            ),
            window("new-window -t =klaudo:", default),
        ]
    );
    drop(daemon);
}

/// A session that a program runs through the Agent SDK gets no window, neither a branch
/// while it runs nor a resumption once it has exited, and a message reaching it is told
/// why. The pane the program was started in is not the session's, so the message is not
/// typed there, and the refused message leaves the session where it was. A session of
/// the editor is still offered a branch.
#[test]
fn a_session_a_program_runs_gets_no_window() {
    let (temporary, calls, chat) = prepare("program");
    let root = temporary.path();
    let daemon = daemon(root);

    let (program, editor) = ("0123456789abcdef", "fedcba9876543210");
    let report_as = |entrypoint: &str, event: &str, session: &str| {
        let mut command = klaudo(root);
        command
            .env("TMUX", format!("{},1,0", root.join("tmux.sock").display()))
            .env("TMUX_PANE", "%1")
            .env("CLAUDE_CODE_ENTRYPOINT", entrypoint);
        report(
            command,
            &json!({"hook_event_name": event, "session_id": session, "cwd": root}),
        );
    };
    report_as("sdk-py", "SessionStart", program);
    report_as("claude-vscode", "SessionStart", editor);
    let to = |id: &str| {
        json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": &id[..8]}]},
        ]}})
    };
    let refusal = "a program runs `01234567` through `sdk-py`, so it is not opened in a terminal";
    chat.replies(OWNER, OWNER, "carry on", &to(program));
    chat.replies(OWNER, OWNER, "carry on", &to(editor));
    let made = collect(&calls, |call| call.markdown.starts_with("`fedcba98` "));
    let said: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| {
            (
                call.markdown.as_str(),
                call.body["reply_markup"].is_object(),
            )
        })
        .collect();
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[0], (refusal, false));
    assert!(
        said[1].0.contains("runs outside tmux") && said[1].1,
        "{said:?}"
    );

    report_as("sdk-py", "SessionEnd", program);
    chat.replies(OWNER, OWNER, "pick it up", &to(program));
    collect(&calls, |call| call.markdown == refusal);
    // The refused message reached no session, so the editor's session is still the
    // most recent.
    chat.says(OWNER, OWNER, "and then");
    let made = collect(&calls, |call| call.markdown.starts_with('`'));
    let reached = made.last().expect("the answer");
    assert!(
        reached.markdown.starts_with("`fedcba98` "),
        "{}",
        reached.markdown
    );
    let log = std::fs::read_to_string(root.join("tmux.log")).unwrap_or_default();
    assert!(
        !log.lines()
            .any(|line| line.starts_with("new-") || line.starts_with("paste-buffer")),
        "{log}"
    );
    drop(daemon);
}

/// `/new` alone offers the projects that ran in its chat, an exited one among them, led by
/// the project of the session the message would reach and then the most recent, and a
/// press on one rewrites the menu into the anchor for it.
#[test]
fn a_new_session_opens_in_a_project_picked_from_a_menu() {
    let (temporary, calls, chat) = prepare("menu");
    let root = temporary.path();
    let daemon = daemon(root);

    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).expect("a project");
    }
    for (event, session, cwd) in [
        ("SessionStart", "bbbbbbbb", root.join("b")),
        ("SessionStart", "cccccccc", project(root)),
        ("SessionStart", "aaaaaaaa", root.join("a")),
        ("SessionEnd", "aaaaaaaa", root.join("a")),
    ] {
        hook(
            root,
            &json!({"hook_event_name": event, "session_id": session, "cwd": cwd}),
        );
    }
    chat.says(OWNER, OWNER, "/new");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let menu = made.last().expect("the menu");
    let labels: Vec<_> = menu.body["reply_markup"]["inline_keyboard"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| row[0]["text"].as_str().expect("a label").to_owned())
        .collect();
    let a = root.join("a").display().to_string();
    let b = root.join("b").display().to_string();
    // Session a was the most recent before it exited, and a message replying to nothing
    // reaches it.
    assert_eq!(labels, [a.clone(), b.clone()]);
    assert_eq!(menu.chat, Some(OWNER));

    let from_b =
        json!({"text": "bbbbbbbb", "entities": [{"type": "code", "offset": 0, "length": 8}]});
    chat.replies(OWNER, OWNER, "/new", &from_b);
    let made = collect(&calls, |call| call.label == "sendMessage");
    let menu = made.last().expect("the menu");
    assert_eq!(
        menu.body["reply_markup"]["inline_keyboard"][0][0]["text"],
        b.as_str()
    );

    chat.presses(OWNER, menu, "new 1");
    let made = collect(&calls, |call| call.label == "deleteMessage");
    let anchor = made
        .iter()
        .find(|call| call.label.starts_with("sendRichMessage"))
        .expect("the anchor");
    // The directory is escaped as prose, which the reader never sees.
    assert_eq!(
        anchor.markdown.replace('\\', ""),
        format!("**a** `new`\n\n{a}")
    );
    // The next message typed replies to the anchor.
    assert_eq!(
        anchor.body["reply_markup"],
        json!({"force_reply": true, "input_field_placeholder": format!("first prompt in {a}")
            .chars().take(64).collect::<String>()})
    );
    assert_eq!(
        made.last().expect("the menu taken back").target,
        Some(menu.id)
    );
    assert!(made.iter().any(|call| call.label == "answerCallbackQuery"));

    // The group's menu holds only the project posting there.
    chat.says(GROUP, OWNER, "/new@klaudo_bot");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let menu = made.last().expect("the menu");
    assert_eq!(
        menu.body["reply_markup"]["inline_keyboard"][0][0]["callback_data"],
        "new 0"
    );
    assert_eq!(
        menu.body["reply_markup"]["inline_keyboard"]
            .as_array()
            .map(Vec::len),
        Some(1)
    );
    drop(daemon);
}

/// A bare name given to `/new` stands for the most recent project of the chat with that
/// name, or else for the directory of that name in home.
#[test]
fn a_bare_name_opens_in_the_most_recent_project_of_that_name() {
    let (temporary, calls, chat) = prepare("named");
    let root = temporary.path();
    let home = root.join("home");
    for dir in [
        root.join("a/klaudo"),
        root.join("b/klaudo"),
        home.join("notes"),
    ] {
        std::fs::create_dir_all(dir).expect("a directory");
    }
    let session = |id: &str, dir: PathBuf, at: u64| {
        json!({
            "id": id,
            "dir": dir,
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "", "last": {"place": {"chat": OWNER, "topic": null}, "message": 5, "at": at}},
        })
    };
    seed_state(
        root,
        &json!([
            session("aaaaaaaaaaaaaaaa", root.join("a/klaudo"), 2000),
            session("bbbbbbbbbbbbbbbb", root.join("b/klaudo"), 1000),
        ]),
    );
    let mut command = klaudo(root);
    command.env("HOME", &home);
    let daemon = run_daemon(root, command);
    let anchored = |name: &str| {
        chat.says(OWNER, OWNER, &format!("/new {name}"));
        let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
        made.last().expect("the answer").markdown.replace('\\', "")
    };

    let a = root.join("a/klaudo").display().to_string();
    assert_eq!(anchored("klaudo"), format!("**klaudo** `new`\n\n{a}"));
    let notes = home.join("notes").canonicalize().expect("a directory");
    assert_eq!(
        anchored("notes"),
        format!("**notes** `new`\n\n{}", notes.display())
    );
    assert_eq!(anchored("nowhere"), "`nowhere` is not a directory");
    drop(daemon);
}

/// `/clear` posts the anchor of a new session in the project of the session a
/// message would reach, and with none, says so.
#[test]
fn a_new_session_opens_in_the_project_a_message_would_reach() {
    let (temporary, calls, chat) = prepare("clear");
    let root = temporary.path();
    let daemon = daemon(root);

    for dir in ["a", "b"] {
        std::fs::create_dir(root.join(dir)).expect("a project");
    }
    chat.says(OWNER, OWNER, "/clear");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert!(
        made.last()
            .expect("the answer")
            .markdown
            .contains("no session has run here")
    );

    for (session, dir) in [("aaaaaaaa", "a"), ("bbbbbbbb", "b")] {
        hook(
            root,
            &json!({"hook_event_name": "SessionStart", "session_id": session, "cwd": root.join(dir)}),
        );
    }
    let anchored = |made: &[Call]| {
        let anchor = made.last().expect("the anchor");
        assert_eq!(anchor.body["reply_markup"]["force_reply"], true);
        anchor.markdown.replace('\\', "")
    };
    let a = root.join("a").display().to_string();
    let b = root.join("b").display().to_string();
    // Session b started last, and a message replying to nothing reaches it.
    chat.says(OWNER, OWNER, "/clear");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert_eq!(anchored(&made), format!("**b** `new`\n\n{b}"));

    let from_a =
        json!({"text": "aaaaaaaa", "entities": [{"type": "code", "offset": 0, "length": 8}]});
    chat.replies(OWNER, OWNER, "/clear@klaudo_bot", &from_a);
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert_eq!(anchored(&made), format!("**a** `new`\n\n{a}"));
    drop(daemon);
}

/// A window whose command exits before its session starts is answered in the chat, and
/// the next reply to that session opens another window rather than waiting for it.
#[test]
fn a_window_closed_before_its_session_started_is_reported() {
    let (temporary, calls, chat) = prepare("closed");
    let root = temporary.path();
    let daemon = daemon(root);

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
    ]}});
    std::fs::write(root.join("closed"), "").expect("the window closes");
    chat.replies(OWNER, OWNER, "pick it up", &replied);
    collect(&calls, |call| {
        call.chat == Some(OWNER)
            && call.markdown.starts_with("Claude Code exited in ")
            && call
                .markdown
                .ends_with(", so this message reached no session")
    });

    chat.replies(OWNER, OWNER, "once more", &replied);
    let log = root.join("tmux.log");
    wait_for(
        || {
            std::fs::read_to_string(&log)
                .is_ok_and(|log| log.lines().filter(|line| line.starts_with("new-")).count() == 2)
        },
        "the second reply opened no window",
    );
    drop(daemon);
}

/// A window whose command exits before its session starts stays open until the chat,
/// in a reply to the message it was opened for, is shown what the command left on the
/// screen, and then closes.
#[test]
fn a_window_that_exits_before_its_session_starts_shows_its_screen() {
    let (temporary, calls, chat) = prepare("exited");
    let root = temporary.path();
    let daemon = daemon(root);

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
    ]}});
    std::fs::write(
        root.join("screen"),
        "No conversation found with session ID: fedcba9876543210\n",
    )
    .expect("the screen");
    std::fs::write(root.join("dead"), "").expect("the command exits");
    chat.replies(OWNER, OWNER, "pick it up", &replied);
    let made = collect(&calls, |call| {
        call.markdown.starts_with("Claude Code exited in ")
    });
    let said = made.last().expect("the report");
    assert_eq!(
        said.markdown,
        format!(
            "Claude Code exited in `{}`, so this message reached no session\n\n```\nNo \
             conversation found with session ID: fedcba9876543210\n```",
            root.display()
        )
    );
    assert_eq!(said.reply["message_id"], 9000);
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    assert!(log.lines().any(|line| line == "kill-pane -t %1"), "{log}");
    drop(daemon);
}

/// Every message waiting on the window that resumes a session is shown the screen its
/// command left on exiting, before the window closes.
#[test]
fn every_message_waiting_on_a_window_that_exits_sees_its_screen() {
    let (temporary, calls, chat) = prepare("exited-twice");
    let root = temporary.path();
    let daemon = daemon(root);

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
    ]}});
    for text in ["pick it up", "and this too"] {
        chat.replies(OWNER, OWNER, text, &replied);
    }
    let log = root.join("log.txt");
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.matches("-> fedcba98").count() == 2),
        "the replies never reached the daemon",
    );
    std::fs::write(root.join("screen"), "No conversation found\n").expect("the screen");
    std::fs::write(root.join("dead"), "").expect("the command exits");
    let reports = std::cell::Cell::new(0);
    let made = collect(&calls, |call| {
        if call.markdown.starts_with("Claude Code exited in ") {
            reports.set(reports.get() + 1);
        }
        reports.get() == 2
    });
    for call in made
        .iter()
        .filter(|call| call.markdown.starts_with("Claude Code exited in "))
    {
        assert!(
            call.markdown
                .ends_with("\n\n```\nNo conversation found\n```"),
            "{}",
            call.markdown
        );
    }
    let tmux = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    assert_eq!(tmux.matches("new-").count(), 1, "{tmux}");
    assert_eq!(tmux.matches("kill-pane -t %1").count(), 1, "{tmux}");
    drop(daemon);
}

/// A session whose command exits as soon as it starts takes in none of the messages
/// waiting on its window, which are shown the screen the command left.
#[test]
fn a_window_that_exits_as_its_session_starts_shows_its_screen() {
    let (temporary, calls, chat) = prepare("exited-started");
    let root = temporary.path();
    let daemon = daemon(root);

    chat.replies(
        OWNER,
        OWNER,
        "pick it up",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    chat.replies(
        OWNER,
        OWNER,
        "pick it up",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    let tmux = root.join("tmux.log");
    wait_for(
        || std::fs::read_to_string(&tmux).is_ok_and(|log| log.contains("new-session")),
        "no window opened",
    );
    std::fs::write(root.join("screen"), "Bye\n").expect("the screen");
    std::fs::write(root.join("dead"), "").expect("the command exits");
    hook_in_pane(
        root,
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "fedcba9876543210",
            "cwd": root,
            "source": "resume",
        }),
    );
    let made = collect(&calls, |call| {
        call.markdown.starts_with("Claude Code exited in ")
    });
    assert!(
        made.last()
            .expect("the report")
            .markdown
            .ends_with("\n\n```\nBye\n```")
    );
    assert!(
        !root.join("typed").exists(),
        "a message was typed into the exited window"
    );
    drop(daemon);
}

/// A window the daemon opened stays open after its command exits only until its session
/// starts, so a session that ends later closes its window.
#[test]
fn a_window_closes_on_exit_once_its_session_starts() {
    let (temporary, _calls, chat) = prepare("started");
    let root = temporary.path();
    let daemon = daemon(root);

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    chat.replies(
        OWNER,
        OWNER,
        "pick it up",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    let log = root.join("tmux.log");
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("new-session")),
        "no window opened",
    );
    hook_in_pane(
        root,
        &json!({
            "hook_event_name": "SessionStart",
            "session_id": "fedcba9876543210",
            "cwd": root,
        }),
    );
    wait_for(
        || {
            std::fs::read_to_string(&log).is_ok_and(|log| {
                log.lines()
                    .any(|line| line == "set-option -p -t %1 remain-on-exit off")
            })
        },
        "the window kept staying open after its command exits",
    );
    drop(daemon);
}

/// A window whose session is late to start shows the chat its screen once, replying to
/// the message that opened it, with a button that attaches to it while it is open.
#[test]
fn a_window_late_to_start_shows_its_screen() {
    let (temporary, calls, chat) = prepare("stalled");
    let root = temporary.path();
    let attached = root.join("attached");
    let program = root.join("attach");
    std::fs::write(
        &program,
        format!("#!/bin/sh\necho \"$1 $2\" >> {}\n", attached.display()),
    )
    .expect("a program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("an executable program");
    configure(root, &json!({"attach_command": program}));
    std::fs::write(
        root.join("screen"),
        " Is this a project you trust?\n\n ❯ No, exit\n   Yes, I trust this folder\n",
    )
    .expect("the screen");
    let daemon = daemon(root);

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
    ]}});
    chat.replies(OWNER, OWNER, "pick it up", &replied);
    let made = collect(&calls, |call| call.markdown.contains("has not started"));
    let said = made.last().expect("the word about the window");
    assert_eq!(
        said.markdown,
        format!(
            "the window opened in `{}` has not started its session\n\n```\n \
             Is this a project you trust?\n ❯ No, exit\n   Yes, I trust this folder\n```",
            root.display()
        )
    );
    assert_eq!(said.chat, Some(OWNER));
    assert_eq!(said.reply["message_id"], 9000);
    assert_eq!(
        said.body["reply_markup"],
        json!({"inline_keyboard": [[{"text": "Attach", "callback_data": "attach %1"}]]})
    );

    chat.presses(OWNER, said, "attach %1");
    let socket = format!("{}/bin/../tmux.sock", root.display());
    wait_for(
        || std::fs::read_to_string(&attached).is_ok_and(|ran| ran == format!("%1 {socket}\n")),
        "the button attached nothing",
    );

    std::fs::write(root.join("closed"), "").expect("the window closes");
    chat.presses(OWNER, said, "attach %1");
    let made = collect(&calls, |call| call.markdown == "that window has closed");
    assert!(
        made.iter()
            .all(|call| !call.markdown.contains("has not started")),
        "the window was shown twice"
    );
    drop(daemon);
}

/// `/attach` runs `attach_command` with the pane of the session a message would reach
/// and its server's socket as arguments, resuming an exited session in a window first,
/// and answers a program that fails with its complaint.
#[test]
fn a_terminal_is_attached_by_the_program_the_config_names() {
    let (temporary, calls, chat) = prepare("attach");
    let root = temporary.path();
    let (attached, refused) = (root.join("attached"), root.join("refused"));
    let program = root.join("attach");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\necho \"$1 $2\" >> {}\n[ ! -e {} ] || {{ echo refused >&2; exit 3; }}\n",
            attached.display(),
            refused.display()
        ),
    )
    .expect("a program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("an executable program");
    configure(root, &json!({"attach_command": program}));
    let daemon = daemon(root);
    // A guest is never attached, so their menu leaves `/attach` out.
    let attaching: Vec<_> = chat
        .menus()
        .iter()
        .map(|menu| {
            let listed = menu["commands"]
                .to_string()
                .contains(r#""command":"attach""#);
            (menu["scope"]["user_id"].as_i64(), listed)
        })
        .collect();
    assert_eq!(
        attaching,
        [(None, true), (Some(OWNER), true), (Some(GUEST), false)]
    );

    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({
                "hook_event_name": event,
                "session_id": "fedcba9876543210",
                "cwd": root,
            }),
        );
    }
    let replied = json!({"rich_message": {"blocks": [
        {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
    ]}});
    chat.replies(OWNER, OWNER, "/attach", &replied);
    let made = collect(&calls, |call| call.label == "setMessageReaction");
    let reaction = made.last().expect("the reaction");
    assert_eq!((reaction.chat, reaction.target), (Some(OWNER), Some(9000)));
    let socket = format!("{}/bin/../tmux.sock", root.display());
    assert_eq!(
        std::fs::read_to_string(&attached).expect("the program ran"),
        format!("%1 {socket}\n")
    );

    std::fs::write(&refused, "").expect("the program fails");
    chat.replies(OWNER, OWNER, "/attach", &replied);
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let said = made.last().expect("the complaint");
    assert_eq!(
        said.markdown,
        format!(
            "`attach_command` failed\n\n```\n{}: refused\n```",
            program.display()
        )
    );
    assert_eq!(said.reply["message_id"], 9000);
    // The second shows the window the first opened.
    assert_eq!(
        std::fs::read_to_string(&attached).expect("the program ran"),
        format!("%1 {socket}\n%1 {socket}\n")
    );
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("tmux was called");
    assert_eq!(
        log.lines().filter(|line| line.starts_with("new-")).count(),
        1
    );
    drop(daemon);
}

/// `/issues` runs `issues_command` in the directory of the session a message would reach,
/// with the text after it, its links and code kept, as its one argument, and posts what
/// the program prints under the session's head.
#[test]
fn issues_are_listed_or_filed_by_the_program_the_env_file_names() {
    let (temporary, calls, chat) = prepare("issues");
    let root = temporary.path();
    let ran = root.join("ran");
    let program = root.join("issues");
    std::fs::write(
        &program,
        format!(
            "#!/bin/sh\nprintf '%s %s [%s]\\n' \"$(pwd -P)\" $# \"$*\" >> {}\n\
             [ $# -eq 0 ] && exec echo '- #1 first'\necho filed\n",
            ran.display()
        ),
    )
    .expect("a program");
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
        .expect("an executable program");
    configure(root, &json!({"issues_command": program}));
    let daemon = daemon(root);
    // A guest is refused the issues, so their menu leaves `/issues` out.
    let listing: Vec<_> = chat
        .menus()
        .iter()
        .map(|menu| {
            let listed = menu["commands"]
                .to_string()
                .contains(r#""command":"issues""#);
            (menu["scope"]["user_id"].as_i64(), listed)
        })
        .collect();
    assert_eq!(
        listing,
        [(None, true), (Some(OWNER), true), (Some(GUEST), false)]
    );

    hook(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": "fedcba9876543210",
            "cwd": project(root)}),
    );
    let said = |text: &str, entities: serde_json::Value| {
        chat.push(
            json!({"chat": {"id": OWNER}, "from": person(OWNER), "text": text,
            "entities": entities,
            "reply_to_message": delivered(from_session("fedcba98"), OWNER)}),
        );
        let made = collect(&calls, |call| call.label == "sendRichMessage silent");
        let said = made.last().expect("the answer");
        assert_eq!(said.reply["message_id"], 9000);
        said.markdown.clone()
    };
    assert_eq!(
        said("/issues", json!([])),
        "**project** `fedcba98`\n\n- #1 first"
    );
    assert_eq!(
        said(
            "/issues fix a\nin b",
            json!([{"type": "code", "offset": 17, "length": 1}])
        ),
        "**project** `fedcba98`\n\nfiled"
    );
    let dir = project(root).canonicalize().expect("the project");
    assert_eq!(
        std::fs::read_to_string(&ran).expect("the program ran"),
        format!("{0} 0 []\n{0} 1 [fix a\nin `b`]\n", dir.display())
    );
    drop(daemon);
}

/// A session in a window the daemon opened, unheard from for longer than `idle_hours`,
/// has its window closed, unless a command it started is still running.
#[test]
fn a_window_idle_for_long_is_closed_unless_a_command_still_runs() {
    let (temporary, _calls, _chat) = prepare("idle");
    let root = temporary.path();
    configure(root, &json!({"idle_hours": 1}));
    let idle = Command::new("sleep")
        .arg("10")
        .spawn()
        .expect("an idle session");
    let busy = Command::new("sh")
        .args(["-c", "sleep 10 & wait"])
        .spawn()
        .expect("a session running a command");
    let hours_ago = now() * 1000 - 2 * 60 * 60 * 1000;
    let running = |id: &str, pid: u32, pane: &str| {
        json!({
            "id": id,
            "dir": project(root),
            "pid": pid,
            "started": started(pid),
            "pane": {"server": root.join("tmux.sock"), "id": pane},
            "idle_since": hours_ago,
            "trail": {"prompt": "", "last": null},
        })
    };
    seed_state(
        root,
        &json!([
            running("0123456789abcdef", idle.id(), "%1"),
            running("fedcba9876543210", busy.id(), "%2"),
        ]),
    );
    let log = root.join("tmux.log");
    let daemon = daemon(root);
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("kill-pane -t %1")),
        "the idle window stayed open",
    );
    std::thread::sleep(GRACE);
    drop(daemon);
    let closed = std::fs::read_to_string(&log).expect("the log");
    for mut session in [idle, busy] {
        let _ = session.kill();
        let _ = session.wait();
    }
    assert_eq!(closed, "kill-pane -t %1\n");
}

/// A window the daemon has just typed a reply into stays open, though its session had
/// been idle until then and the prompt it submits has not been reported yet.
#[test]
fn a_window_just_typed_into_is_not_closed_for_idling() {
    let (temporary, _calls, chat) = prepare("typed");
    let root = temporary.path();
    configure(root, &json!({"idle_hours": 1}));
    // A reply is typed into the session.
    let (session, pid) = terminal(root);
    // Idle for just short of the hour when the daemon starts.
    let margin = 4000;
    seed_state(
        root,
        &json!([{
            "id": "0123456789abcdef",
            "dir": project(root),
            "pid": pid,
            "started": started(pid),
            "pane": {"server": root.join("tmux.sock"), "id": "%1"},
            "idle_since": now() * 1000 - 60 * 60 * 1000 + margin,
            "trail": {"prompt": "", "last": null},
        }]),
    );
    let started = Instant::now();
    let log = root.join("tmux.log");
    let daemon = daemon(root);
    chat.replies(
        GROUP,
        OWNER,
        "carry on",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "01234567"}]},
        ]}}),
    );
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("send-keys")),
        "the reply was never typed",
    );
    assert!(
        started.elapsed() < Duration::from_millis(margin),
        "the reply was typed after the window fell due"
    );
    std::thread::sleep(Duration::from_millis(margin).saturating_sub(started.elapsed()) + GRACE);
    drop(daemon);
    let typed = std::fs::read_to_string(&log).expect("the log");
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
    assert!(!typed.contains("kill-pane"), "tmux was called with {typed}");
}

/// `/cancel` closes the reply box in its topic with a message of its own, which stays
/// since the box returns once it is gone, and reaches no session.
#[test]
fn cancel_closes_the_reply_box_in_its_topic() {
    let (temporary, calls, chat) = prepare("cancel");
    let root = temporary.path();
    in_topic_77(root);
    let daemon = daemon(root);

    chat.says_in(GROUP, 77, OWNER, "/cancel");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let sent: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| {
            (
                call.body["message_thread_id"].clone(),
                call.body["reply_markup"].clone(),
            )
        })
        .collect();
    assert_eq!(sent, [(json!(77), json!({"remove_keyboard": true}))]);
    assert!(made.iter().all(|call| call.label != "deleteMessage"));
    drop(daemon);
}

/// Seeds a session in a window of the daemon's tmux session for each process of
/// `processes`, and one outside tmux.
fn seed_windows(root: &std::path::Path, processes: &[u32]) {
    let running = |index: usize, pid: u32, pane: serde_json::Value| {
        json!({
            "id": format!("{index}{:015}", 0),
            "dir": project(root),
            "pid": pid,
            "started": started(pid),
            "pane": pane,
            "idle_since": now() * 1000,
            "trail": {"prompt": "", "last": null},
        })
    };
    let mut sessions: Vec<_> = processes
        .iter()
        .enumerate()
        .map(|(index, &pid)| {
            let pane = json!({"server": root.join("tmux.sock"), "id": format!("%{index}")});
            running(index + 1, pid, pane)
        })
        .collect();
    sessions.push(running(9, std::process::id(), serde_json::Value::Null));
    seed_state(root, &serde_json::Value::Array(sessions));
}

/// `/exit` closes every window the daemon opened, which ends the session there, marks
/// the message and says how many sessions it ended.
#[test]
fn exit_closes_every_window_the_daemon_opened() {
    let (temporary, calls, chat) = prepare("exit");
    let root = temporary.path();
    let mut idle: Vec<_> = (0..2)
        .map(|_| {
            Command::new("sleep")
                .arg("10")
                .spawn()
                .expect("an idle session")
        })
        .collect();
    seed_windows(
        root,
        &idle.iter().map(std::process::Child::id).collect::<Vec<_>>(),
    );
    let daemon = daemon(root);

    chat.says(GROUP, OWNER, "/exit");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    drop(daemon);
    for session in &mut idle {
        let _ = session.kill();
        let _ = session.wait();
    }
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the log");
    let closed: Vec<_> = log
        .lines()
        .filter(|line| line.starts_with("kill"))
        .collect();
    assert_eq!(closed, ["kill-pane -t %0", "kill-pane -t %1"]);
    assert!(made.iter().any(|call| call.label == "setMessageReaction"));
    let said: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| call.markdown.as_str())
        .collect();
    assert_eq!(said, ["closed the windows of 2 sessions"]);
}

/// `/exit` closes no window while a session in one is busy, and lists the busy ones.
#[test]
fn exit_closes_nothing_while_a_session_is_busy() {
    let (temporary, calls, chat) = prepare("exit-busy");
    let root = temporary.path();
    let idle = Command::new("sleep")
        .arg("10")
        .spawn()
        .expect("an idle session");
    let busy = Command::new("sh")
        .args(["-c", "sleep 10 & wait"])
        .spawn()
        .expect("a session running a command");
    seed_windows(root, &[idle.id(), busy.id()]);
    let daemon = daemon(root);

    chat.says(GROUP, OWNER, "/exit");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    drop(daemon);
    for mut session in [idle, busy] {
        let _ = session.kill();
        let _ = session.wait();
    }
    let log = std::fs::read_to_string(root.join("tmux.log")).unwrap_or_default();
    assert!(!log.contains("kill"), "tmux was called with {log}");
    assert!(made.iter().all(|call| call.label != "setMessageReaction"));
    let said: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| call.markdown.as_str())
        .collect();
    let dir = project(root).display().to_string();
    assert_eq!(
        said,
        [format!(
            "closed no window, since these are busy: `20000000` in `{dir}`"
        )]
    );
}

/// A background subagent reports nothing until it finishes, so `/exit` closes no window
/// while the last `Stop` of a session there listed a background task still running.
#[test]
fn exit_closes_nothing_while_a_background_task_runs() {
    let (temporary, calls, chat) = prepare("exit-background");
    let root = temporary.path();
    let stop = json!({
        "hook_event_name": "Stop",
        "session_id": "1000000000000000",
        "cwd": project(root),
        "last_assistant_message": "started it",
        "background_tasks": [{"id": "a1", "type": "subagent", "status": "running"}],
        "session_crons": [],
    });
    let (mut session, pid) = reporting_terminal(root, &[stop]);
    seed_windows(root, &[pid]);
    let daemon = daemon(root);
    std::fs::write(root.join("go-0"), "").expect("a go");
    let state = root.join("state/klaudo/state.json");
    wait_for(
        || {
            std::fs::read_to_string(&state)
                .is_ok_and(|state| state.contains(r#""background":true"#))
        },
        "the background task was never recorded",
    );
    // The terminal execs `sleep` once it has reported the event, and runs no command.
    wait_for(
        || {
            std::fs::read(format!("/proc/{pid}/cmdline"))
                .is_ok_and(|line| line.starts_with(b"sleep"))
        },
        "the terminal never went idle",
    );

    chat.says(GROUP, OWNER, "/exit");
    let made = collect(&calls, |call| call.markdown.starts_with("closed"));
    drop(daemon);
    let _ = session.kill();
    let _ = session.wait();
    let log = std::fs::read_to_string(root.join("tmux.log")).unwrap_or_default();
    assert!(!log.contains("kill"), "tmux was called with {log}");
    let said: Vec<_> = made
        .iter()
        .filter(|call| call.markdown.starts_with("closed"))
        .map(|call| call.markdown.as_str())
        .collect();
    let dir = project(root).display().to_string();
    assert_eq!(
        said,
        [format!(
            "closed no window, since these are busy: `10000000` in `{dir}`"
        )]
    );
}
