use std::time::Duration;

use serde_json::json;

use crate::common::{GROUP, OWNER, collect, daemon, hook, klaudo, prepare, project, wait_for};

/// A message sent while the daemon registers its commands is meant for that daemon, so
/// it is answered however long registering takes.
#[test]
fn a_message_sent_while_the_daemon_starts_is_answered() {
    let (temporary, calls, chat) = prepare("starting");
    let root = temporary.path();
    // The three lists of commands take longer than the second a message's date counts in.
    chat.hold_commands(Duration::from_millis(400));
    let daemon = daemon(root);

    chat.says(OWNER, OWNER, "/usage");
    collect(&calls, |call| call.label == "sendMessage");
    drop(daemon);
}

/// A session idle through a restart of the daemon stays reachable, and so does one that
/// ended before it, though the daemon that heard them was killed with no chance to
/// write anything on its way out. Both stay reachable after a reboot too, which clears
/// the runtime directory and may give the id of a session's process to another, and a
/// message resumes the one that was running.
#[test]
fn what_the_daemon_knows_outlives_a_restart() {
    let (temporary, calls, chat) = prepare("restart");
    let root = temporary.path();
    let daemon = daemon(root);

    for (event, session, cwd) in [
        ("SessionStart", "0123456789abcdef", project(root).as_path()),
        ("SessionStart", "fedcba9876543210", root),
        ("SessionEnd", "fedcba9876543210", root),
    ] {
        hook(
            root,
            &json!({"hook_event_name": event, "session_id": session, "cwd": cwd}),
        );
    }
    // Answered once the events ahead of it are in, from a topic no session has run in.
    chat.says_in(OWNER, 5, OWNER, "anyone");
    collect(&calls, |call| {
        call.markdown.starts_with("no session has run here")
    });
    drop(daemon);
    std::fs::remove_file(root.join("run/klaudo/listen.sock")).expect("the old socket");
    let daemon = self::daemon(root);

    chat.replies(
        OWNER,
        OWNER,
        "pick it up",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    chat.says(GROUP, OWNER, "carry on");
    collect(&calls, |call| {
        call.chat == Some(GROUP) && call.markdown.starts_with("`01234567` ")
    });
    let resumed = std::fs::read_to_string(root.join("tmux.log")).expect("tmux was called");
    assert_eq!(resumed.matches("--resume 'fedcba9876543210'").count(), 1);
    drop(daemon);

    std::fs::remove_dir_all(root.join("run")).expect("the runtime directory");
    std::fs::create_dir(root.join("run")).expect("a fresh runtime directory");
    // The test is the process of the running session, so the reboot gives its id to
    // another process by changing when the recorded one started.
    let state = root.join("state/klaudo/state.json");
    let mut running: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state).expect("the state")).expect("JSON");
    for session in running.as_array_mut().expect("the running sessions") {
        session["started"] = json!(session["started"].as_u64().expect("a start") + 1);
    }
    std::fs::write(&state, running.to_string()).expect("the state");
    let daemon = self::daemon(root);
    chat.replies(
        OWNER,
        OWNER,
        "pick it up again",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "fedcba98"}]},
        ]}}),
    );
    chat.says(GROUP, OWNER, "carry on again");
    let windows = |session: &str| {
        std::fs::read_to_string(root.join("tmux.log"))
            .unwrap_or_default()
            .lines()
            .filter(|line| line.ends_with(&format!("--resume '{session}'")))
            .count()
    };
    wait_for(
        || windows("fedcba9876543210") == 2 && windows("0123456789abcdef") == 1,
        "a session was forgotten at the reboot",
    );
    drop(daemon);
}

/// A call the binary cannot act on says how to call it, the help of the binary ends with
/// how `klaudo send` is called, and a file that is not there is named, both without a
/// panic.
#[test]
fn the_command_line_explains_itself() {
    let (temporary, _calls, _chat) = prepare("usage");
    let root = temporary.path();
    let run = |args: &[&str]| klaudo(root).args(args).output().expect("run klaudo");

    for (asked, usage) in [
        (&["--help"][..], "Usage: klaudo [COMMAND]"),
        (&["-h"], "Usage: klaudo [COMMAND]"),
        (&["send", "--help"], "Usage: klaudo send <FILES>..."),
    ] {
        let help = run(asked);
        assert!(help.status.success(), "{asked:?}");
        assert!(
            String::from_utf8_lossy(&help.stdout).contains(usage),
            "{asked:?}"
        );
    }
    let help = run(&["--help"]);
    assert!(
        String::from_utf8_lossy(&help.stdout).contains("\n\nUsage: klaudo send <FILES>...\n\n"),
        "{help:?}"
    );

    for wrong in [&["send"][..], &["sned", "a"]] {
        let misused = run(wrong);
        assert_eq!(misused.status.code(), Some(2), "{wrong:?}");
        assert!(
            String::from_utf8_lossy(&misused.stderr).starts_with("error: "),
            "{wrong:?}"
        );
    }

    let file = root.join("build.log");
    std::fs::write(&file, "all green").expect("the file to send");
    let path = file.to_str().expect("a UTF-8 path");
    let missing = run(&["send", path, "/definitely/not/here"]);
    assert_eq!(missing.status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&missing.stderr),
        "klaudo: /definitely/not/here: No such file or directory (os error 2)\n"
    );

    // Nothing is listening in this root, which is what a stopped daemon looks like.
    let alone = run(&["send", path]);
    assert_eq!(alone.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&alone.stderr).starts_with("klaudo: the daemon at "));
}
