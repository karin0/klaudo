use serde_json::json;

use crate::common::{
    GROUP, OWNER, STRANGER, collect, daemon, drained, from_session, hook, now, prepare, project,
    seed_state, started, terminal, wait_for,
};

mod guests;
mod slash_commands;
mod typing;
mod windows;

/// A message that replies to nothing still names a session: the most recent one in the
/// chat it was sent in. These sessions run outside tmux, so what the daemon says
/// back names where the message went and the terminal that session is on. A reply to a
/// message that names no session goes nowhere.
#[test]
fn a_message_replying_to_nothing_goes_to_the_most_recent_session_in_its_chat() {
    let (temporary, calls, chat) = prepare("unaddressed");
    let root = temporary.path();
    let daemon = daemon(root);

    // The later session sorts first, so what answers is the most recent one rather than
    // the first one the daemon happens to hold. No group lists the throwaway root, so the
    // session there, the most recent of all, is the private chat's.
    for (session, cwd) in [
        ("fedcba9876543210", project(root).as_path()),
        ("0123456789abcdef", project(root).as_path()),
        ("89abcdef01234567", root),
    ] {
        hook(
            root,
            &json!({
                "hook_event_name": "SessionStart",
                "session_id": session,
                "cwd": cwd,
            }),
        );
    }
    // Only the configured user is answered, whoever else shares the group, and the
    // answer goes back to the chat the message came from.
    chat.says(GROUP, STRANGER, "carry on");
    chat.says(GROUP, OWNER, "carry on");
    // A reply goes where the message it replies to says, and a message that names no
    // session, such as a later file of an album, is no reason to guess one.
    chat.replies(
        GROUP,
        OWNER,
        "carry on",
        &json!({"message_id": 5, "text": "a file"}),
    );
    chat.says(OWNER, OWNER, "carry on");

    let made = collect(&calls, |call| call.chat == Some(OWNER));
    let unnamed = "the message replied to names no session";
    assert_eq!(
        made.iter()
            .filter(|call| call.markdown == unnamed)
            .map(|call| call.chat)
            .collect::<Vec<_>>(),
        [Some(GROUP)]
    );
    let answers: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage") && call.markdown != unnamed)
        .map(|call| {
            let (address, why) = call
                .markdown
                .split_once(' ')
                .expect("an address and a reason");
            // The sessions run outside tmux, so a message reaching one is answered by
            // the offer to branch it.
            assert!(
                why.starts_with("runs outside tmux"),
                "the answer reads {:?}",
                call.markdown
            );
            (call.chat, address)
        })
        .collect();
    assert_eq!(
        answers,
        [(Some(GROUP), "`01234567`"), (Some(OWNER), "`89abcdef`")],
        "only the owner's messages are answered, each by a session of its own chat"
    );
    drop(daemon);
}

/// A directory and its sessions are reached from the chat it belongs to alone, whoever
/// writes from another.
#[test]
fn a_session_is_reached_from_the_chat_of_its_directory_alone() {
    let (temporary, calls, chat) = prepare("other-chat");
    let root = temporary.path();
    let daemon = daemon(root);
    // No group lists the throwaway root, so its session is the private chat's.
    for (session, cwd) in [
        ("0123456789abcdef", project(root).as_path()),
        ("89abcdef01234567", root),
    ] {
        hook(
            root,
            &json!({"hook_event_name": "SessionStart", "session_id": session, "cwd": cwd}),
        );
    }
    chat.replies(OWNER, OWNER, "carry on", &from_session("01234567"));
    chat.replies(GROUP, OWNER, "carry on", &from_session("89abcdef"));
    chat.says(GROUP, OWNER, &format!("/new {}", root.display()));

    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let answers: Vec<_> = made
        .iter()
        .map(|call| (call.chat, call.markdown.replace('\\', "")))
        .collect();
    let refused = |chat: i64, dir: &std::path::Path| {
        (
            Some(chat),
            format!("`{}` belongs to another chat", dir.display()),
        )
    };
    assert_eq!(
        answers,
        [
            refused(OWNER, &project(root)),
            refused(GROUP, root),
            refused(GROUP, root),
        ]
    );
    drop(daemon);
}

/// A reply typed into a running session is the last message of its conversation, so the
/// next message replying to nothing follows it there, past a session that posted later
/// and was active later.
#[test]
fn a_message_after_a_reply_follows_it() {
    let (temporary, calls, chat) = prepare("follows");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let seen = now() * 1000;
    let (replied, other) = ("0123456789abcdef", "fedcba9876543210");
    seed_state(
        root,
        &json!([
            {
                "id": replied,
                "dir": project(root),
                "pid": pid,
                "started": started(pid),
                "pane": {"server": root.join("tmux.sock"), "id": "%1"},
                "idle_since": seen - 1000,
                "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": null}, "message": 10, "at": seen - 1000}},
            },
            {
                "id": other,
                "dir": project(root),
                "pid": std::process::id(),
                "started": started(std::process::id()),
                "pane": null,
                "idle_since": seen,
                "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": null}, "message": 20, "at": seen}},
            },
        ]),
    );
    let log = root.join("tmux.log");
    let daemon = daemon(root);
    let entered = || {
        std::fs::read_to_string(&log)
            .unwrap_or_default()
            .matches("Enter")
            .count()
    };
    chat.replies(
        GROUP,
        OWNER,
        "carry on",
        &json!({"message_id": 10, "text": "01234567",
            "entities": [{"type": "code", "offset": 0, "length": 8}]}),
    );
    wait_for(|| entered() == 1, "the reply was never typed");
    chat.says(GROUP, OWNER, "and then");
    wait_for(
        || entered() == 2,
        "the message after it was not typed there",
    );
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
    assert!(
        drained(&calls)
            .iter()
            .all(|call| !call.markdown.starts_with("`fedcba98`")),
        "the other session answered"
    );
}
