use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;

use crate::common::{
    Call, Chat, GROUP, GUEST, OTHER_GROUP, OWNER, collect, configure, daemon, delivered, drained,
    hook, hook_in_pane, in_topic_77, klaudo, now, person, prepare, project, replying_to, report,
    seed_state, started, terminal, typed, wait_for, within,
};

/// A topic holds its own sessions: a message there reaches only a session whose
/// home is that topic, everything said back goes into the topic it answers, and a turn
/// the terminal starts follows the session to the topic it last posted in.
#[test]
fn a_topic_holds_its_own_sessions() {
    let (temporary, calls, chat) = prepare("topic");
    let root = temporary.path();
    let session = "0123456789abcdef";
    let seen = now_millis();
    // The session last posted in topic 77 of the group, and its process is the test.
    seed_state(
        root,
        &json!([{
            "id": session,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": seen,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 77}, "message": 5, "at": seen}},
        }]),
    );
    let daemon = daemon(root);

    chat.says_in(GROUP, 78, OWNER, "anyone");
    chat.says(GROUP, OWNER, "anyone");
    chat.says_in(GROUP, 77, OWNER, "anyone");
    let made = collect(&calls, |call| call.markdown.starts_with("`01234567` "));
    let answered: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| {
            (
                call.markdown.split_once(' ').expect("a reason").0,
                call.body["message_thread_id"].as_i64(),
            )
        })
        .collect();
    assert_eq!(
        answered,
        [("no", Some(78)), ("no", None), ("`01234567`", Some(77))]
    );

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session,
            "cwd": project(root),
            "prompt": "from the terminal",
        }),
    );
    hook(
        root,
        &json!({
            "hook_event_name": "Stop",
            "session_id": session,
            "last_assistant_message": "done",
        }),
    );
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let sent: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage "))
        .collect();
    assert_eq!(sent.len(), 2, "the prompt and the answer");
    assert!(
        sent.iter()
            .all(|call| call.body["message_thread_id"] == json!(77)),
        "the turn stays in the topic"
    );
    assert_eq!(sent[1].reply, replying_to(sent[0].id));
    drop(daemon);
}

/// A session resumed in the terminal after it exited posts in the topic it last posted
/// in before it exited.
#[test]
fn a_resumed_session_returns_to_its_topic() {
    let (temporary, calls, _chat) = prepare("resumed-topic");
    let root = temporary.path();
    let session = "0123456789abcdef";
    seed_state(
        root,
        &json!([{
            "id": session,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 77}, "message": 5, "at": 0}},
        }]),
    );
    let daemon = daemon(root);

    for event in ["SessionEnd", "SessionStart"] {
        hook(
            root,
            &json!({"hook_event_name": event, "session_id": session, "cwd": project(root)}),
        );
    }
    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session,
            "cwd": project(root),
            "prompt": "from the terminal",
        }),
    );
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let prompt = made
        .iter()
        .find(|call| call.label.starts_with("sendRichMessage"))
        .expect("the prompt");
    assert_eq!(prompt.body["message_thread_id"], json!(77));
    drop(daemon);
}

/// A session that has not posted yet goes to the topic of the most recent session of its
/// project.
#[test]
fn a_new_session_takes_the_topic_of_its_project() {
    let (temporary, calls, _chat) = prepare("project-topic");
    let root = temporary.path();
    seed_state(
        root,
        &json!([{
            "id": "0123456789abcdef",
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 77}, "message": 5, "at": 0}},
        }]),
    );
    let daemon = daemon(root);

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "fedcba9876543210",
            "cwd": project(root),
            "prompt": "from a new terminal",
        }),
    );
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let prompt = made
        .iter()
        .find(|call| call.label.starts_with("sendRichMessage"))
        .expect("the prompt");
    assert_eq!(prompt.body["message_thread_id"], json!(77));
    drop(daemon);
}

/// In a forum, a project whose sessions stand outside every topic gets a topic of its
/// own, named after it, for its next new session, and the sessions after it follow.
#[test]
fn a_project_without_a_topic_opens_one_in_a_forum() {
    let (temporary, calls, chat) = prepare("project-opens-topic");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    seed_state(
        root,
        &json!([{
            "id": "0123456789abcdef",
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": null}, "message": 5, "at": 0}},
        }]),
    );
    let daemon = daemon(root);

    let mut topics = Vec::new();
    for session in ["fedcba9876543210", "aaaabbbbccccdddd"] {
        hook(
            root,
            &json!({
                "hook_event_name": "UserPromptSubmit",
                "session_id": session,
                "cwd": project(root),
                "prompt": "from a new terminal",
            }),
        );
        let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
        let opened: Vec<_> = made
            .iter()
            .filter(|call| call.label == "createForumTopic")
            .map(|call| (call.id, call.body.clone()))
            .collect();
        topics.extend(opened);
        let prompt = made.last().expect("the prompt");
        assert_eq!(prompt.chat, Some(GROUP));
        assert_eq!(
            prompt.body["message_thread_id"],
            json!(topics.first().expect("a topic").0)
        );
    }
    assert_eq!(
        topics.iter().map(|(_, body)| body).collect::<Vec<_>>(),
        [&json!({"chat_id": GROUP, "name": "project"})]
    );
    drop(daemon);
}

/// A running session of a project moved to another forum since the daemon last ran
/// moves into a topic opened there for its project.
#[test]
fn a_project_moved_to_another_forum_takes_its_sessions_into_a_topic_there() {
    let (temporary, calls, chat) = prepare("project-moves");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let id = in_topic_77(root);
    configure(
        root,
        &json!({"chats": [{"id": OTHER_GROUP, "projects": [project(root)]}]}),
    );
    let daemon = daemon(root);

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": id,
            "cwd": project(root),
            "prompt": "carry on",
        }),
    );
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let topic = made
        .iter()
        .find(|call| call.label == "createForumTopic")
        .expect("a topic for the project");
    assert_eq!(
        topic.body,
        json!({"chat_id": OTHER_GROUP, "name": "project"})
    );
    let prompt = made.last().expect("the prompt");
    assert_eq!(prompt.chat, Some(OTHER_GROUP));
    assert_eq!(prompt.body["message_thread_id"], json!(topic.id));
    drop(daemon);
}

/// A session of a test, running in topic `topic` of the group, and the record of the
/// topics the daemon gave the running icon, as it left them.
fn lit_in(root: &Path, topic: i64, shown: &[i64]) -> &'static str {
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
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": topic}, "message": 5, "at": 0}},
        }]),
    );
    let shown: Vec<_> = shown.iter().map(|&topic| json!([GROUP, topic])).collect();
    std::fs::write(
        root.join("state/klaudo/icons.json"),
        json!(shown).to_string(),
    )
    .expect("the icons");
    id
}

/// Waits until the topic icons `chat` has accepted are `icons`, each as `(topic, icon)`.
fn shown(chat: &Chat, icons: &[(i64, &str)]) {
    let icons: Vec<_> = icons
        .iter()
        .map(|&(topic, icon)| (GROUP, topic, icon.to_owned()))
        .collect();
    wait_for(
        || chat.icons() == icons,
        &format!("icons {icons:?}, got {:?}", chat.icons()),
    );
}

/// In a forum, a topic shows the running icon while a session runs there and the
/// default icon once none does. A daemon that starts gives the running icon to each topic
/// where a session runs, and the default icon to each other topic it had given the
/// running icon.
#[test]
fn a_topic_shows_whether_a_session_runs_there() {
    let (temporary, _calls, chat) = prepare("topic-icon");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let running = lit_in(root, 77, &[99]);
    let daemon = daemon(root);
    shown(&chat, &[(77, "bulb"), (99, "")]);

    hook(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": running, "cwd": project(root)}),
    );
    shown(&chat, &[(77, "bulb"), (99, ""), (77, "")]);

    hook(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": "fedcba9876543210",
            "cwd": project(root), "source": "startup"}),
    );
    shown(&chat, &[(77, "bulb"), (99, ""), (77, ""), (77, "bulb")]);
    drop(daemon);
}

/// A topic that already shows the icon a daemon starting gives it, which a forum refuses
/// to set again, counts as showing it, so the daemon clears it once its session exits.
#[test]
fn a_topic_already_showing_the_icon_counts_as_given_it() {
    let (temporary, _calls, chat) = prepare("topic-icon-kept");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let running = lit_in(root, 77, &[]);
    let first = daemon(root);
    shown(&chat, &[(77, "bulb")]);
    drop(first);

    let icons = root.join("state/klaudo/icons.json");
    std::fs::write(&icons, "[]").expect("the icons");
    let daemon = daemon(root);
    wait_for(
        || std::fs::read_to_string(&icons).is_ok_and(|icons| icons == format!("[[{GROUP},77]]")),
        "the topic never counted as showing the icon",
    );
    hook(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": running, "cwd": project(root)}),
    );
    shown(&chat, &[(77, "bulb"), (77, "")]);
    drop(daemon);
}

/// A topic whose icon Telegram refused to change is given it again once the topics where
/// a session runs change.
#[test]
fn a_topic_icon_refused_is_set_again_at_the_next_change() {
    let (temporary, _calls, chat) = prepare("topic-icon-refused");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let running = lit_in(root, 77, &[77, 99]);
    chat.icons_refused.0.store(true, Ordering::Relaxed);
    let daemon = daemon(root);
    wait_for(
        || {
            chat.icons_refused
                .1
                .lock()
                .expect("the refused icons")
                .len()
                == 2
        },
        "the daemon never set the icons",
    );
    chat.icons_refused.0.store(false, Ordering::Relaxed);

    hook(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": running, "cwd": project(root)}),
    );
    shown(&chat, &[(77, ""), (99, "")]);
    drop(daemon);
}

/// The session `0123456789abcdef` of a test, exited after standing outside every topic
/// of the forum.
fn exited_in_general(root: &Path) -> &'static str {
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
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": null}, "message": 5, "at": 0}},
        }]),
    );
    id
}

/// In a forum, a session resumed from the terminal after standing outside every topic
/// moves into a topic opened for its project.
#[test]
fn a_session_resumed_outside_every_topic_of_a_forum_moves_into_one() {
    let (temporary, calls, chat) = prepare("resumed-opens-topic");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let id = exited_in_general(root);
    let daemon = daemon(root);

    for event in [
        json!({"hook_event_name": "SessionEnd", "session_id": id, "cwd": project(root)}),
        json!({"hook_event_name": "SessionStart", "session_id": id, "cwd": project(root), "source": "resume"}),
        json!({"hook_event_name": "UserPromptSubmit", "session_id": id, "cwd": project(root), "prompt": "again"}),
    ] {
        hook(root, &event);
    }
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let topic = made
        .iter()
        .find(|call| call.label == "createForumTopic")
        .expect("a topic for the project");
    assert_eq!(topic.body, json!({"chat_id": GROUP, "name": "project"}));
    let prompt = made.last().expect("the prompt");
    assert_eq!(prompt.body["message_thread_id"], json!(topic.id));
    drop(daemon);
}

/// In a forum, a session that a message outside every topic resumes stays there.
#[test]
fn a_session_resumed_by_the_chat_outside_every_topic_stays_there() {
    let (temporary, calls, chat) = prepare("resumed-in-general");
    let root = temporary.path();
    chat.forum.store(true, Ordering::Relaxed);
    let id = exited_in_general(root);
    let daemon = daemon(root);

    hook(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": id, "cwd": project(root)}),
    );
    chat.says(GROUP, OWNER, "carry on");
    let log = root.join("tmux.log");
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("--resume")),
        "no session was resumed",
    );
    for event in [
        json!({"hook_event_name": "SessionStart", "session_id": id, "cwd": project(root), "source": "resume"}),
        json!({"hook_event_name": "UserPromptSubmit", "session_id": id, "cwd": project(root), "prompt": "carry on"}),
        json!({"hook_event_name": "Stop", "session_id": id, "last_assistant_message": "carried on"}),
    ] {
        hook(root, &event);
    }
    let made = collect(&calls, |call| call.markdown.ends_with("carried on"));
    assert!(
        made.iter().all(|call| call.label != "createForumTopic"),
        "{:?}",
        made.iter().map(|call| &call.label).collect::<Vec<_>>()
    );
    let answer = made.last().expect("the answer");
    assert_eq!(answer.chat, Some(GROUP));
    assert!(
        answer.body["message_thread_id"].is_null(),
        "{:?}",
        answer.body
    );
    drop(daemon);
}

/// A session opened from a topic belongs to that topic from its first event, even
/// where another session of its project posted elsewhere.
#[test]
fn a_new_session_belongs_to_the_topic_it_was_asked_from() {
    let (temporary, calls, chat) = prepare("new-topic");
    let root = temporary.path();
    seed_state(
        root,
        &json!([{
            "id": "0123456789abcdef",
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": 0,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 77}, "message": 5, "at": 0}},
        }]),
    );
    let daemon = daemon(root);
    let dir = project(root).display().to_string();

    chat.says_in(GROUP, 78, OWNER, &format!("/new {dir}"));
    collect(&calls, |call| {
        call.body["reply_markup"]["force_reply"] == json!(true)
    });
    chat.push(json!({
        "chat": {"id": GROUP},
        "from": person(OWNER),
        "text": "hello",
        "message_thread_id": 78,
        "is_topic_message": true,
        "reply_to_message": delivered(
            json!({
                "message_thread_id": 78,
                "is_topic_message": true,
                "rich_message": {"blocks": [
                    {"type": "paragraph", "text": [{"type": "code", "text": "new"}]},
                    {"type": "paragraph", "text": dir},
                ]},
            }),
            GROUP,
        ),
    }));
    let log = root.join("tmux.log");
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("new-session")),
        "the reply opened no window",
    );

    // Its first event comes before the prompt, as a trust dialog's does.
    hook(
        root,
        &json!({
            "hook_event_name": "Notification",
            "session_id": "fedcba9876543210",
            "cwd": project(root),
            "message": "Claude needs your permission",
        }),
    );
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let notice = made.last().expect("the notification");
    assert_eq!(notice.body["message_thread_id"], json!(78));
    drop(daemon);
}

/// A topic holding no session reaches no session outside every topic, whether the user
/// named it or a message outside every topic of a private chat in topic mode opened it.
#[test]
fn a_topic_reaches_no_session_outside_it() {
    let (temporary, calls, chat) = prepare("implicit");
    let root = temporary.path();
    let seen = now_millis();
    // The session started in the terminal and has posted nothing yet.
    seed_state(
        root,
        &json!([{
            "id": "0123456789abcdef",
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": seen,
            "trail": {"prompt": "", "last": null},
        }]),
    );
    let daemon = daemon(root);

    chat.says_in(GROUP, 78, OWNER, "anyone");
    chat.opens(GROUP, 79, OWNER, "anyone");
    let made = collect(&calls, |call| call.body["message_thread_id"] == json!(79));
    let answered: Vec<_> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage"))
        .map(|call| {
            (
                call.markdown.split_once(' ').expect("a reason").0,
                call.body["message_thread_id"].as_i64(),
            )
        })
        .collect();
    assert_eq!(answered, [("no", Some(78)), ("no", Some(79))]);
    drop(daemon);
}

/// A message replying to nothing in a topic reaches the session at home there heard
/// from last, resumed once it has exited, ahead of a session outside every topic heard
/// from since.
#[test]
fn a_topic_resumes_its_latest_session() {
    let (temporary, _calls, chat) = prepare("topic-resume");
    let root = temporary.path();
    let seen = now_millis();
    let (outside, exited) = ("0123456789abcdef", "fedcba9876543210");
    seed_state(
        root,
        &json!([
            {
                "id": exited,
                "dir": project(root),
                "pid": std::process::id(),
                "started": started(std::process::id()),
                "pane": null,
                "idle_since": seen - 1000,
                "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 79}, "message": 5, "at": seen - 1000}},
            },
            {
                "id": outside,
                "dir": project(root),
                "pid": std::process::id(),
                "started": started(std::process::id()),
                "pane": null,
                "idle_since": seen,
                "trail": {"prompt": "", "last": null},
            },
        ]),
    );
    let daemon = daemon(root);

    hook(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": exited, "cwd": project(root)}),
    );
    chat.opens(GROUP, 79, OWNER, "carry on");
    let log = root.join("commands");
    wait_for(
        || {
            std::fs::read_to_string(&log).is_ok_and(|log| {
                log.lines()
                    .any(|line| line.ends_with(&format!("--resume '{exited}'")))
            })
        },
        "the topic's exited session was not resumed",
    );
    drop(daemon);
}

/// A session ending leaves it as recent as it was, so the most recent one
/// before either ended stays the latest of its topic.
#[test]
fn a_topic_resumes_its_most_recent_session_whichever_ended_last() {
    let (temporary, _calls, chat) = prepare("topic-ended-last");
    let root = temporary.path();
    let seen = now_millis();
    let (earlier, later) = ("0123456789abcdef", "fedcba9876543210");
    let session = |id: &str, seen: u128| {
        json!({
            "id": id,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": seen,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 79}, "message": 5, "at": seen}},
        })
    };
    seed_state(
        root,
        &json!([session(earlier, seen - 2000), session(later, seen - 1000)]),
    );
    let daemon = daemon(root);

    for id in [later, earlier] {
        hook(
            root,
            &json!({"hook_event_name": "SessionEnd", "session_id": id, "cwd": project(root)}),
        );
    }
    chat.opens(GROUP, 79, OWNER, "carry on");
    let log = root.join("commands");
    wait_for(
        || std::fs::read_to_string(&log).is_ok_and(|log| log.contains("--resume")),
        "no session was resumed",
    );
    let log = std::fs::read_to_string(&log).expect("the tmux log");
    assert!(log.contains(&format!("--resume '{later}'")), "{log}");
    drop(daemon);
}

/// A session that started in a topic and has said nothing there yet stays behind one
/// whose message the topic shows, though it started later.
#[test]
fn a_topic_message_passes_a_session_that_has_said_nothing() {
    let (temporary, _calls, chat) = prepare("topic-silent");
    let root = temporary.path();
    let at = now() * 1000 - 1000;
    let (spoke, silent) = ("0123456789abcdef", "fedcba9876543210");
    seed_state(
        root,
        &json!([{
            "id": spoke,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": at,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 79}, "message": 5, "at": at}},
        }]),
    );
    let daemon = daemon(root);
    for (event, id) in [("SessionEnd", spoke), ("SessionStart", silent)] {
        hook(
            root,
            &json!({"hook_event_name": event, "session_id": id, "cwd": project(root)}),
        );
    }
    chat.says_in(GROUP, 79, OWNER, "carry on");
    let log = root.join("tmux.log");
    wait_for(
        || {
            std::fs::read_to_string(&log)
                .is_ok_and(|log| log.contains(&format!("--resume '{spoke}'")))
        },
        "the session that spoke was not resumed",
    );
    drop(daemon);
}

/// A message replying to nothing in a topic reaches the session that left the topic's
/// last message, whichever session was active since, and a message typed into a session
/// is the last message of that session.
#[test]
fn a_topic_message_reaches_the_session_that_left_its_last_message() {
    let (temporary, calls, chat) = prepare("topic-newest");
    let root = temporary.path();
    let seen = now_millis();
    let (quiet, talked) = ("0123456789abcdef", "fedcba9876543210");
    let session = |id: &str, idle_since: u128, message: i64, at: u128| {
        json!({
            "id": id,
            "dir": project(root),
            "pid": std::process::id(),
            "started": started(std::process::id()),
            "pane": null,
            "idle_since": idle_since,
            "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 79}, "message": message, "at": at}},
        })
    };
    seed_state(
        root,
        &json!([
            session(quiet, seen, 10, seen - 2000),
            session(talked, seen - 1000, 20, seen - 1000),
        ]),
    );
    let daemon = daemon(root);
    for id in [quiet, talked] {
        hook(
            root,
            &json!({"hook_event_name": "SessionEnd", "session_id": id, "cwd": project(root)}),
        );
    }

    let send = |message: i64, replied: serde_json::Value| {
        chat.deliver(json!({"message": {
            "message_id": message,
            "date": now(),
            "chat": {"id": GROUP},
            "from": person(OWNER),
            "text": "carry on",
            "message_thread_id": 79,
            "is_topic_message": true,
            "reply_to_message": delivered(replied, GROUP),
        }}));
    };
    let opened = json!({"message_id": 79, "message_thread_id": 79,
        "forum_topic_created": {"name": "a topic", "icon_color": 7_322_096}});
    send(100, opened.clone());
    send(
        101,
        json!({"message_id": 10, "message_thread_id": 79, "is_topic_message": true,
            "text": "01234567", "entities": [{"type": "code", "offset": 0, "length": 8}]}),
    );
    send(102, opened);
    let log = root.join("commands");
    wait_for(
        || {
            std::fs::read_to_string(&log).is_ok_and(|log| {
                [quiet, talked]
                    .iter()
                    .all(|id| log.contains(&format!("--resume '{id}'")))
            })
        },
        "both sessions were not resumed",
    );
    let log = std::fs::read_to_string(&log).expect("the window commands");
    let first = log.lines().find(|line| line.contains("--resume"));
    assert!(
        first.is_some_and(|line| line.ends_with(&format!("'{talked}'"))),
        "the first message resumes the session with the newer message: {log}"
    );

    // The resumed session starts outside tmux, so each message waiting for it is
    // answered with why it could not be typed.
    hook(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": quiet, "cwd": project(root)}),
    );
    let made = collect(&calls, |call| call.markdown.starts_with("`01234567` "));
    let taken = made
        .iter()
        .filter(|call| call.markdown.starts_with("`01234567` "))
        .count();
    assert_eq!(taken, 2, "the reply and the message after it");
    drop(daemon);
}

/// `/resume` offers the sessions of the project a message would reach, the most recent
/// first, with a way back to the projects of its chat, and a press on a session
/// posts an anchor addressed to it that replies to the last message it left, taking the
/// menu back.
#[test]
fn a_session_is_resumed_from_a_menu_of_its_project() {
    let (temporary, calls, chat) = prepare("resume-menu");
    let root = temporary.path();
    let daemon = daemon(root);

    let first = "1111111111111111";
    for event in [
        json!({"hook_event_name": "UserPromptSubmit", "session_id": first, "cwd": root,
            "prompt": "tidy up the build scripts and nothing else\nsecond line"}),
        json!({"hook_event_name": "Stop", "session_id": first, "cwd": root,
            "last_assistant_message": "tidied"}),
        json!({"hook_event_name": "SessionEnd", "session_id": first, "cwd": root}),
        json!({"hook_event_name": "SessionStart", "session_id": "2222222222222222", "cwd": root}),
    ] {
        hook(root, &event);
    }
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let answer = made.last().expect("the answer").id;

    chat.says(OWNER, OWNER, "/resume");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let sessions = made.last().expect("the sessions");
    assert_eq!(
        sessions.markdown,
        format!("Resume a session in {}:", root.display())
    );
    chat.presses(OWNER, sessions, "projects");
    let made = collect(&calls, |call| call.label == "editMessageText");
    let projects = made.last().expect("the projects");
    assert_eq!(projects.markdown, "Resume a session in:");
    chat.presses(OWNER, projects, "resume 0");
    let made = collect(&calls, |call| call.label == "editMessageText");
    let menu = made.last().expect("the sessions");
    assert_eq!(
        menu.markdown,
        format!("Resume a session in {}:", root.display())
    );
    let buttons: Vec<_> = menu.body["reply_markup"]["inline_keyboard"]
        .as_array()
        .expect("rows")
        .iter()
        .map(|row| {
            (
                row[0]["text"].as_str().expect("a label"),
                row[0]["callback_data"].as_str().expect("its data"),
            )
        })
        .collect();
    let [(latest, _), (earlier, data), (_, "projects")] = buttons[..] else {
        panic!("the menu holds {buttons:?}");
    };
    assert!(latest.starts_with("22222222 · "), "{latest:?}");
    assert!(
        earlier.starts_with("11111111 · ")
            && earlier.ends_with(" ago · tidy up the build scripts and nothing el…"),
        "{earlier:?}"
    );
    assert_eq!(data, format!("session {first}"));

    chat.presses(OWNER, menu, data);
    let made = collect(&calls, |call| call.label == "deleteMessage");
    let anchor = made
        .iter()
        .find(|call| call.label.starts_with("sendRichMessage"))
        .expect("the anchor");
    assert!(anchor.markdown.starts_with("**"), "{:?}", anchor.markdown);
    assert!(
        anchor.markdown.contains(" `11111111`\n\n"),
        "{:?}",
        anchor.markdown
    );
    assert_eq!(anchor.reply, replying_to(answer));
    assert_eq!(
        anchor.body["reply_markup"],
        json!({"force_reply": true, "input_field_placeholder": "prompt for 11111111"})
    );
    assert_eq!(
        made.last().expect("the menu taken back").target,
        menu.target
    );
    drop(daemon);
}

/// The anchor `/resume` posts for `session` in topic `topic` of the group, picked from
/// the menu of the group's one project, and the calls made from the press on.
fn summon(chat: &Chat, calls: &Receiver<Call>, session: &str, topic: i64) -> (Call, Vec<Call>) {
    chat.says_in(GROUP, topic, OWNER, "/resume");
    let made = collect(calls, |call| call.label == "sendMessage");
    let projects = made.last().expect("the projects");
    chat.presses_in(OWNER, projects, "resume 0", Some(topic));
    let made = collect(calls, |call| call.label == "editMessageText");
    let sessions = made.last().expect("the sessions");
    chat.presses_in(OWNER, sessions, &format!("session {session}"), Some(topic));
    let made = collect(calls, |call| call.label == "deleteMessage");
    let anchor = made
        .iter()
        .position(|call| call.label.starts_with("sendRichMessage"))
        .expect("the anchor");
    (made[anchor].clone(), made)
}

/// The anchor `/resume` posts moves a session there, whether it is idle or has exited,
/// so its next turn from the terminal is posted under the anchor's topic.
#[test]
fn a_session_goes_where_resume_summons_it() {
    let (temporary, calls, chat) = prepare("summon");
    let root = temporary.path();
    let daemon = daemon(root);
    let (idle, ended) = ("1111111111111111", "2222222222222222");
    for event in [
        json!({"hook_event_name": "UserPromptSubmit", "session_id": idle, "cwd": project(root), "prompt": "a"}),
        json!({"hook_event_name": "Stop", "session_id": idle, "last_assistant_message": "done a"}),
        json!({"hook_event_name": "UserPromptSubmit", "session_id": ended, "cwd": project(root), "prompt": "b"}),
        json!({"hook_event_name": "Stop", "session_id": ended, "last_assistant_message": "done b"}),
        json!({"hook_event_name": "SessionEnd", "session_id": ended, "cwd": project(root)}),
    ] {
        hook(root, &event);
    }
    collect(&calls, |call| call.markdown.ends_with("done b"));

    let anchors = [
        summon(&chat, &calls, idle, 78).0,
        summon(&chat, &calls, ended, 79).0,
    ];
    assert_eq!(anchors[0].body["message_thread_id"], json!(78));
    assert_eq!(anchors[1].body["message_thread_id"], json!(79));

    for (session, topic) in [(idle, 78), (ended, 79)] {
        for event in [
            json!({"hook_event_name": "SessionStart", "session_id": session, "cwd": project(root)}),
            json!({"hook_event_name": "UserPromptSubmit", "session_id": session, "cwd": project(root), "prompt": "again"}),
        ] {
            hook(root, &event);
        }
        let made = collect(&calls, |call| {
            call.markdown
                .ends_with("<blockquote expandable>again</blockquote>")
        });
        let prompt = made.last().expect("the prompt");
        assert_eq!(prompt.body["message_thread_id"], json!(topic), "{session}");
    }
    drop(daemon);
}

/// The topic each session's next prompt is posted in.
fn prompted_in(root: &Path, calls: &Receiver<Call>, sessions: &[&str]) -> Vec<serde_json::Value> {
    sessions
        .iter()
        .map(|session| {
            hook(
                root,
                &json!({"hook_event_name": "UserPromptSubmit", "session_id": session, "cwd": project(root), "prompt": "again"}),
            );
            let made = collect(calls, |call| call.markdown.ends_with("<blockquote expandable>again</blockquote>"));
            made.last().expect("the prompt").body["message_thread_id"].clone()
        })
        .collect()
}

/// `/split` moves the session a message reaches to a topic opened for it alone, named
/// after its latest prompt, while a new session of its project still takes the topic the
/// project's sessions are in, however many times the session was split.
#[test]
fn a_split_session_goes_to_a_topic_of_its_own() {
    let (temporary, calls, chat) = prepare("split");
    let root = temporary.path();
    let split = in_topic_77(root);
    let daemon = daemon(root);

    // Split again from the topic it was split to, the session still stands for topic 77.
    let mut topic = 77;
    for _ in 0..2 {
        chat.says_in(GROUP, topic, OWNER, "/split");
        let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
        let opened = made
            .iter()
            .find(|call| call.label == "createForumTopic")
            .expect("the topic");
        assert_eq!(
            opened.body,
            json!({"chat_id": GROUP, "name": "fix the parser"})
        );
        let anchor = made.last().expect("the anchor");
        assert_eq!(anchor.body["message_thread_id"], json!(opened.id));
        topic = opened.id;
    }

    assert_eq!(
        prompted_in(root, &calls, &[split, "fedcba9876543210"]),
        [json!(topic), json!(77)]
    );
    drop(daemon);
}

/// A session in pane `%1`, the one tmux shows the terminal `session` runs on, that last
/// posted in topic 77 after the prompt `fix the parser`, while another session of its
/// project, outside tmux, posted in topic 88 since.
fn branching_in_topic_77(root: &Path, pid: u32) -> &'static str {
    branching_in(root, pid, &json!({"chat": GROUP, "topic": 77}))
}

/// A session in pane `%1`, the one tmux shows the terminal `session` runs on, that last
/// posted at `place` after the prompt `fix the parser`, while another session of its
/// project, outside tmux, posted in topic 88 since.
fn branching_in(root: &Path, pid: u32, place: &serde_json::Value) -> &'static str {
    let id = "0123456789abcdef";
    let seen = now() * 1000;
    seed_state(
        root,
        &json!([
            {
                "id": id,
                "dir": project(root),
                "pid": pid,
                "started": started(pid),
                "pane": {"server": root.join("tmux.sock"), "id": "%1"},
                "idle_since": seen - 1000,
                "trail": {"prompt": "fix the parser", "last": {"place": place, "message": 5, "at": seen - 1000}},
            },
            {
                "id": "1111111111111111",
                "dir": project(root),
                "pid": std::process::id(),
                "started": started(std::process::id()),
                "pane": null,
                "idle_since": seen,
                "trail": {"prompt": "", "last": {"place": {"chat": GROUP, "topic": 88}, "message": 6, "at": seen}},
            },
        ]),
    );
    id
}

/// Reports that branch `branch` started in pane `%1`, as `/branch` does, with no title:
/// the session there ends ahead of the branch's start.
fn branched_in_pane(root: &Path, branch: &str) {
    hook_in_pane(
        root,
        &json!({"hook_event_name": "SessionEnd", "session_id": "0123456789abcdef",
            "cwd": project(root), "reason": "resume"}),
    );
    hook_in_pane(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": branch,
            "cwd": project(root), "source": "fork"}),
    );
}

/// Sends `texts` in topic 77 one by one, each once the one before it was typed.
fn typed_in_topic_77(root: &Path, chat: &Chat, texts: &[&str]) {
    typed(root, texts, |text| chat.says_in(GROUP, 77, OWNER, text));
}

/// A branch `/branch` sent from the chat made goes to a topic of its own, named after the
/// latest prompt it carried over, while the session it branched from stays where it was,
/// and `/branch` is answered with a link to that topic. A prompt sent ahead of `/branch`
/// and submitted while it waits leaves it waiting.
#[test]
fn a_branch_sent_from_the_chat_goes_to_a_topic_of_its_own() {
    let (temporary, calls, chat) = prepare("branch");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let original = branching_in_topic_77(root, pid);
    let daemon = daemon(root);

    typed_in_topic_77(root, &chat, &["carry on", "/branch"]);
    hook_in_pane(
        root,
        &json!({"hook_event_name": "UserPromptSubmit", "session_id": original,
            "cwd": project(root), "prompt": "carry on"}),
    );
    let branch = "fedcba9876543210";
    branched_in_pane(root, branch);
    let made = collect(&calls, |call| call.markdown.starts_with("branched"));
    let opened = made
        .iter()
        .find(|call| call.label == "createForumTopic")
        .expect("the topic");
    assert_eq!(
        opened.body,
        json!({"chat_id": GROUP, "name": "carry on (Branch)"})
    );
    let receipt = made.last().expect("the receipt");
    assert_eq!(
        receipt.markdown,
        format!(
            "branched `01234567` into [a topic of its own](https://t.me/c/1/{})",
            opened.id
        )
    );
    assert_eq!(receipt.body["message_thread_id"], json!(77));
    assert_eq!(receipt.reply, replying_to(9000));

    assert_eq!(
        prompted_in(root, &calls, &[branch, original]),
        [json!(opened.id), json!(77)]
    );
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A branch `/branch` sent from the chat made outside every topic stays there, and
/// `/branch` is answered with the branch's head. A name that is not a path goes to Claude
/// Code, even one that names a project.
#[test]
fn a_branch_sent_outside_every_topic_answers_with_its_head() {
    let (temporary, calls, chat) = prepare("branch-headed");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    branching_in(root, pid, &json!({"chat": GROUP, "topic": null}));
    let daemon = daemon(root);

    let head = json!({"rich_message": {"blocks": [{"type": "paragraph", "text": [
        {"type": "bold", "text": "project"}, " ", {"type": "code", "text": "01234567"},
    ]}]}});
    typed(root, &["/branch project"], |text| {
        chat.replies(GROUP, OWNER, text, &head);
    });
    let branch = "fedcba9876543210";
    branched_in_pane(root, branch);
    let made = collect(&calls, |call| call.markdown.contains("branched"));
    assert!(made.iter().all(|call| call.label != "createForumTopic"));
    let receipt = made.last().expect("the receipt");
    assert!(
        receipt
            .markdown
            .ends_with("** `fedcba98`\n\nbranched `01234567`"),
        "{}",
        receipt.markdown
    );
    assert_eq!(receipt.body["chat_id"], json!(GROUP));
    assert_eq!(receipt.reply, replying_to(9000));
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A `/branch` sent from the chat that a prompt sent after it passed, as one Claude Code
/// refused does, opens no topic for a branch made later in the terminal.
#[test]
fn a_branch_sent_from_the_chat_is_forgotten_once_a_later_prompt_runs() {
    let (temporary, calls, chat) = prepare("branch-refused");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let original = branching_in_topic_77(root, pid);
    let daemon = daemon(root);

    typed_in_topic_77(root, &chat, &["/branch", "carry on"]);
    hook_in_pane(
        root,
        &json!({"hook_event_name": "UserPromptSubmit", "session_id": original,
            "cwd": project(root), "prompt": "carry on"}),
    );
    let branch = "fedcba9876543210";
    branched_in_pane(root, branch);
    assert_eq!(prompted_in(root, &calls, &[branch]), [json!(77)]);
    assert!(
        drained(&calls)
            .iter()
            .all(|call| call.label != "createForumTopic")
    );
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A branch `/branch` typed in the terminal made stays in the topic of the session it
/// branched from, which leaves the pane to it.
#[test]
fn a_branch_typed_in_the_terminal_stays_in_its_topic() {
    let (temporary, calls, _chat) = prepare("branch-typed");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let original = branching_in_topic_77(root, pid);
    let daemon = daemon(root);

    let branch = "fedcba9876543210";
    branched_in_pane(root, branch);
    assert_eq!(prompted_in(root, &calls, &[branch]), [json!(77)]);
    let running = std::fs::read_to_string(root.join("state/klaudo/state.json")).expect("the state");
    assert!(!running.contains(original), "{running}");
    assert!(
        drained(&calls)
            .iter()
            .all(|call| call.label != "createForumTopic")
    );
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A branch of a project whose sessions are outside every topic stays there with
/// them.
#[test]
fn a_branch_outside_every_topic_stays_there() {
    let (temporary, calls, _chat) = prepare("branch-untopiced");
    let root = temporary.path();
    let daemon = daemon(root);

    let branch = "fedcba9876543210";
    hook(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": branch, "cwd": project(root),
            "source": "fork", "session_title": "a (Branch)"}),
    );
    assert_eq!(
        prompted_in(root, &calls, &[branch]),
        [serde_json::Value::Null]
    );
    assert!(
        drained(&calls)
            .iter()
            .all(|call| call.label != "createForumTopic")
    );
    drop(daemon);
}

/// A message to a session outside tmux is answered with a button, whose press by the
/// message's sender opens a window running a branch of the session, which stays in the
/// session's topic and is typed the message, where the turn answering it replies to it.
#[test]
fn a_session_outside_tmux_is_branched_once_confirmed() {
    let (temporary, calls, chat) = prepare("fork");
    let root = temporary.path();
    let original = in_topic_77(root);
    let daemon = daemon(root);

    chat.says_in(GROUP, 77, OWNER, "try another way");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    let confirmation = made.last().expect("the confirmation");
    assert!(
        confirmation.markdown.contains("runs outside tmux"),
        "{}",
        confirmation.markdown
    );
    assert_eq!(confirmation.reply, replying_to(9000));
    let data = format!("fork {original}");
    let asked = json!({"message_id": 9000, "date": now(), "chat": {"id": GROUP},
        "from": person(OWNER), "text": "try another way",
        "message_thread_id": 77, "is_topic_message": true});
    // Only the sender of the message confirms it.
    chat.presses_replying(GUEST, confirmation, &data, Some(77), &asked);
    chat.presses_replying(OWNER, confirmation, &data, Some(77), &asked);
    let made = collect(&calls, |call| call.label == "deleteMessage");
    assert_eq!(
        made.last().expect("the deletion").target,
        Some(confirmation.id)
    );
    let commands = std::fs::read_to_string(root.join("commands")).expect("a window was opened");
    assert_eq!(
        commands.lines().collect::<Vec<_>>(),
        [format!("claude --resume '{original}' --fork-session")]
    );

    // The branch reports from the pane of the window, as `claude --fork-session` does,
    // with no title.
    std::fs::write(
        root.join("start.json"),
        json!({"hook_event_name": "SessionStart", "session_id": "fedcba9876543210",
            "cwd": project(root), "source": "fork"})
        .to_string(),
    )
    .expect("an event");
    let mut branch = within(root, "script")
        .args([
            "-qc",
            "tty > tty; \"$KLAUDO\" < start.json; exec sleep 30",
            "/dev/null",
        ])
        .env("KLAUDO", env!("CARGO_BIN_EXE_klaudo"))
        .env("SHELL", "/bin/sh")
        .env(
            "TMUX",
            format!("{},1,0", root.join("bin/../tmux.sock").display()),
        )
        .env("TMUX_PANE", "%1")
        .current_dir(root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()
        .expect("a branch on a terminal");
    let typed = root.join("typed");
    wait_for(
        || std::fs::read_to_string(&typed).is_ok_and(|typed| typed == "try another way"),
        "the message was never typed into the branch",
    );
    for event in [
        json!({"hook_event_name": "UserPromptSubmit", "session_id": "fedcba9876543210",
            "cwd": project(root), "prompt": "try another way"}),
        json!({"hook_event_name": "Stop", "session_id": "fedcba9876543210",
            "last_assistant_message": "tried"}),
    ] {
        hook(root, &event);
    }
    let made = collect(&calls, |call| call.markdown.ends_with("tried"));
    assert!(made.iter().all(|call| call.label != "createForumTopic"));
    let answer = made.last().expect("the answer");
    assert_eq!(answer.body["message_thread_id"], json!(77));
    assert_eq!(answer.reply, replying_to(9000));
    let _ = branch.kill();
    let _ = branch.wait();
    drop(daemon);
}

/// `/branch <directory> <name>` opens a window in that directory, a path from `~` or `/`,
/// running a branch of the session the message would reach under the name. The branch goes to a topic of that
/// name, `/branch` is answered with a link to it, and the session it branched from stays
/// where it was. A directory that does not exist, or that belongs to another chat, is
/// answered.
#[test]
fn a_branch_into_another_directory_runs_in_a_window_there() {
    let (temporary, calls, chat) = prepare("branch-into");
    let root = temporary.path();
    let original = in_topic_77(root);
    let other = project(root).join("other");
    std::fs::create_dir(&other).expect("another directory");
    let private = root.join("private");
    std::fs::create_dir(&private).expect("a directory no group lists");
    let daemon = daemon(root);

    chat.says_in(GROUP, 77, OWNER, "/branch ~/nowhere try it");
    let made = collect(&calls, |call| call.markdown.contains("not a directory"));
    assert_eq!(
        made.last().expect("the answer").markdown,
        "`~/nowhere` is not a directory"
    );
    chat.says_in(GROUP, 77, OWNER, &format!("/branch {}", private.display()));
    let made = collect(&calls, |call| call.markdown.contains("another chat"));
    assert!(
        made.last()
            .expect("the answer")
            .markdown
            .ends_with("private` belongs to another chat")
    );
    assert!(!root.join("commands").exists());

    chat.says_in(
        GROUP,
        77,
        OWNER,
        &format!("/branch {} try it there", other.display()),
    );
    let commands = root.join("commands");
    wait_for(|| commands.exists(), "no window was opened");
    let log = std::fs::read_to_string(root.join("tmux.log")).expect("the tmux log");
    assert!(
        log.contains(&format!(" -c {} -n other ", other.display())),
        "{log}"
    );
    assert_eq!(
        std::fs::read_to_string(&commands)
            .expect("the window's command")
            .lines()
            .collect::<Vec<_>>(),
        [format!(
            "claude --resume '{original}' --fork-session --name 'try it there'"
        )]
    );

    // The branch reports from the pane of the window, which the recording tmux names.
    let branch = "fedcba9876543210";
    let mut command = klaudo(root);
    command
        .env(
            "TMUX",
            format!("{},1,0", root.join("bin/../tmux.sock").display()),
        )
        .env("TMUX_PANE", "%1");
    report(
        command,
        &json!({"hook_event_name": "SessionStart", "session_id": branch, "cwd": other,
            "source": "fork", "session_title": "try it there"}),
    );
    let made = collect(&calls, |call| call.markdown.starts_with("branched"));
    let opened = made
        .iter()
        .find(|call| call.label == "createForumTopic")
        .expect("the topic");
    assert_eq!(
        opened.body,
        json!({"chat_id": GROUP, "name": "try it there"})
    );
    let receipt = made.last().expect("the receipt");
    assert_eq!(
        receipt.markdown,
        format!(
            "branched `01234567` into [a topic of its own](https://t.me/c/1/{})",
            opened.id
        )
    );
    assert_eq!(receipt.body["message_thread_id"], json!(77));
    assert_eq!(receipt.reply, replying_to(9000));
    assert_eq!(
        prompted_in(root, &calls, &[branch, original]),
        [json!(opened.id), json!(77)]
    );
    drop(daemon);
}

/// A turn summoned while it runs goes on under the anchor: the message showing it moves
/// there, and the answer replies to the anchor, while the prompt stays where it was.
#[test]
fn a_running_turn_goes_on_where_resume_summons_it() {
    let (temporary, calls, chat) = prepare("summon-turn");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";
    hook(
        root,
        &json!({"hook_event_name": "UserPromptSubmit", "session_id": session,
            "cwd": project(root), "prompt": "work"}),
    );
    hook(
        root,
        &json!({"hook_event_name": "MessageDisplay", "session_id": session,
            "message_id": "m1", "index": 0, "delta": "working"}),
    );
    let made = collect(&calls, |call| call.markdown.contains("working"));
    let prompt = made
        .iter()
        .find(|call| {
            call.markdown
                .ends_with("<blockquote expandable>work</blockquote>")
        })
        .expect("the prompt");
    let live = made
        .iter()
        .rfind(|call| {
            call.label.starts_with("sendRichMessage") && call.markdown.contains("working")
        })
        .expect("the turn on screen");
    assert_eq!(live.body["message_thread_id"], json!(null));

    let (anchor, made) = summon(&chat, &calls, session, 78);
    assert!(
        made.iter()
            .any(|call| call.label == "deleteMessage" && call.target == Some(live.id)),
        "the turn's message stays behind"
    );
    let moved = made
        .iter()
        .rfind(|call| {
            call.label.starts_with("sendRichMessage") && call.markdown.contains("working")
        })
        .expect("the turn on screen again");
    assert_eq!(moved.body["message_thread_id"], json!(78));
    assert_eq!(moved.reply, replying_to(anchor.id));

    hook(
        root,
        &json!({"hook_event_name": "Stop", "session_id": session,
            "last_assistant_message": "working"}),
    );
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let answer = made
        .iter()
        .find(|call| call.label == "sendRichMessage ring")
        .expect("the answer");
    assert_eq!(answer.body["message_thread_id"], json!(78));
    assert_eq!(answer.reply, replying_to(anchor.id));
    assert!(
        made.iter()
            .any(|call| call.label == "deleteMessage" && call.target == Some(moved.id)),
        "the moved message goes once the answer is in"
    );
    assert_eq!(prompt.body["message_thread_id"], json!(null));
    drop(daemon);
}

/// `/rewind` copies an exited session's conversation up to the end of the turn the
/// message it replies to belongs to, or else of its latest compaction, into a session of
/// its own, whose head quotes the first prompt left out as its sender wrote it, and a
/// reply resumes the copy from.
#[test]
fn a_rewound_copy_resumes_from_the_end_of_a_turn() {
    let (temporary, calls, chat) = prepare("rewind");
    let root = temporary.path();
    let daemon = daemon(root);
    let id = "0123456789abcdef";
    let transcript = root.join(format!("{id}.jsonl"));
    let typed = |uuid: &str, prompt: &str, content: String| {
        json!({"type": "user", "uuid": uuid, "promptId": prompt, "sessionId": id,
            "message": {"content": content}})
    };
    let said = |uuid: &str, prompt: &str| typed(uuid, prompt, format!("{uuid} *said*"));
    let lines = [
        said("u1", "p1aaaaaa-1"),
        json!({"type": "system", "subtype": "compact_boundary", "uuid": "b", "sessionId": id}),
        said("summary", "c"),
        said("u2", "p2aaaaaa-2"),
        typed(
            "u3",
            "p3aaaaaa-3",
            "<system-reminder>\nEach prompt inside a guest tag was sent by a guest.\n\
             </system-reminder>\n<guest name=\"Alice\">\nu3 *said*\n</guest>"
                .to_owned(),
        ),
    ];
    let text: String = lines.iter().map(|line| line.to_string() + "\n").collect();
    std::fs::write(&transcript, text).expect("the transcript");
    for event in ["SessionStart", "SessionEnd"] {
        hook(
            root,
            &json!({"hook_event_name": event, "session_id": id,
                "cwd": root, "transcript_path": transcript}),
        );
    }
    let head = |address: &str| {
        json!({"rich_message": {"blocks": [{"type": "paragraph", "text": [
            {"type": "bold", "text": "project"}, " ", {"type": "code", "text": address},
        ]}]}})
    };
    let mut seen = vec![format!("{id}.jsonl")];
    let mut rewind = |address: &str| {
        chat.replies(OWNER, OWNER, "/rewind", &head(address));
        let made = collect(&calls, |call| call.markdown.contains("rewound"));
        let said = made.last().expect("the copy's head").markdown.clone();
        let copies: Vec<_> = std::fs::read_dir(root)
            .expect("the root")
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| {
                Path::new(name)
                    .extension()
                    .is_some_and(|extension| extension == "jsonl")
                    && !seen.contains(name)
            })
            .collect();
        let [copy] = &copies[..] else {
            panic!("copies {copies:?}");
        };
        seen.push(copy.clone());
        let copy = copy.trim_end_matches(".jsonl").to_owned();
        let kept = std::fs::read_to_string(root.join(format!("{copy}.jsonl"))).expect("the copy");
        (copy, said, kept.lines().count())
    };

    let (copy, said, kept) = rewind("01234567");
    assert!(
        said.ends_with(&format!(
            "** `{}`\n\nrewound `01234567`, leaving out\n\n<blockquote expandable>u2 *said*</blockquote>",
            &copy[..8]
        )),
        "{said}"
    );
    assert_eq!(kept, 3);
    let (_, said, kept) = rewind("01234567/p2aaaaaa");
    assert!(
        said.ends_with("<blockquote expandable>u3 *said*</blockquote>"),
        "{said}"
    );
    assert_eq!(kept, 4);

    chat.replies(OWNER, OWNER, "carry on", &head(&copy[..8]));
    wait_for(
        || {
            std::fs::read_to_string(root.join("commands"))
                .is_ok_and(|commands| commands.contains(&format!("claude --resume '{copy}'")))
        },
        "a reply did not resume the copy",
    );
    drop(daemon);
}

fn now_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("a clock after 1970")
        .as_millis()
}
