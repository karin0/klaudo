use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use serde_json::json;

use crate::common::{Call, collect, daemon, hook, prepare, project, replying_to};

mod files;
mod rich_messages;
mod segments;
mod tool_calls;
mod usage_figures;

#[test]
fn a_turn_posts_the_prompt_and_replies_to_it_once_per_segment() {
    let (temporary, calls, _chat) = prepare("segments");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session,
            "cwd": project(root),
            "prompt": "what does it do",
        }),
    );

    for (message, index, delta) in [
        ("m1", 0, "first "),
        ("m1", 1, "segment "),
        ("m1", 2, "text"),
        ("m2", 0, "second segment"),
    ] {
        hook(
            root,
            &json!({
                "hook_event_name": "MessageDisplay",
                "session_id": session,
                "message_id": message,
                "index": index,
                "delta": delta,
            }),
        );
        std::thread::sleep(Duration::from_millis(400));
    }

    hook(
        root,
        &json!({
            "hook_event_name": "Stop",
            "session_id": session,
            "last_assistant_message": "second segment",
        }),
    );

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            // The turn opens with what was asked, which the rest of it replies to.
            (
                "silent",
                "<blockquote expandable>what does it do</blockquote>".to_owned()
            ),
            // The second segment starting is what tells the first one it is complete.
            ("silent", "first segment text".to_owned()),
            // Stop carries the last segment's text and makes the one sound of the turn.
            ("ring", "second segment".to_owned()),
        ]
    );
    let sent: Vec<&Call> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage "))
        .collect();
    assert_eq!(
        sent[0].markdown,
        "**project** `01234567`\n\n<blockquote expandable>what does it do</blockquote>"
    );
    assert_eq!(sent[0].reply, json!(null), "the prompt opens the thread");
    // A prompt deleted from the chat leaves the answer to it a message of its own.
    let reply = replying_to(sent[0].id);
    assert!(
        sent[1..].iter().all(|call| call.reply == reply),
        "every message of the turn replies to the prompt"
    );
    drop(daemon);
}

/// A prompt submitted while a turn is running is queued by Claude Code and reported
/// under the running turn's id, so the turn it eventually gets is announced by the
/// first event carrying an id of its own. Each turn must still answer its own prompt.
#[test]
fn a_prompt_queued_during_a_turn_gets_a_thread_of_its_own() {
    let (temporary, calls, _chat) = prepare("queue");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "fedcba9876543210";
    let first = "aaaaaaaa-1111";
    let second = "bbbbbbbb-2222";

    // "second ask" is submitted while the first turn is running, which is why Claude
    // Code reports it under that turn's id. The queued turn's own id appears with its
    // first delta, and that is what has to open a thread of its own.
    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "first ask", "prompt_id": first}),
        json!({"hook_event_name": "MessageDisplay", "prompt_id": first, "message_id": "m1", "index": 0, "delta": "one"}),
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "second ask", "prompt_id": first}),
        json!({"hook_event_name": "Stop", "prompt_id": first, "last_assistant_message": "one"}),
        json!({"hook_event_name": "MessageDisplay", "prompt_id": second, "message_id": "m2", "index": 0, "delta": "two"}),
        json!({"hook_event_name": "Stop", "prompt_id": second, "last_assistant_message": "two"}),
    ];
    for mut event in turn {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        let streaming = event["hook_event_name"] == json!("MessageDisplay");
        hook(root, &event);
        if streaming {
            std::thread::sleep(Duration::from_millis(400));
        }
    }

    let made = collect(&calls, |call| {
        call.label == "sendRichMessage ring" && call.markdown.ends_with("\n\ntwo")
    });
    assert_eq!(
        holding(&made),
        [
            (
                "silent",
                "<blockquote expandable>first ask</blockquote>".to_owned()
            ),
            (
                "silent",
                "<blockquote expandable>second ask</blockquote>".to_owned()
            ),
            ("ring", "one".to_owned()),
            ("ring", "two".to_owned()),
        ]
    );
    let sent: Vec<&Call> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage "))
        .collect();
    // A queued prompt has no turn yet, so its head addresses the session alone.
    assert_eq!(
        sent[1].markdown,
        "**project** `fedcba98`\n\n<blockquote expandable>second ask</blockquote>"
    );
    assert_eq!(
        sent[2].reply,
        replying_to(sent[0].id),
        "the first answer replies to the first ask"
    );
    assert_eq!(
        sent[3].reply,
        replying_to(sent[1].id),
        "the queued turn replies to the prompt that was queued"
    );
    assert!(
        sent[3]
            .markdown
            .starts_with("**project** `fedcba98/bbbbbbbb`"),
        "the queued turn's head reads {:?}",
        sent[3].markdown
    );
    drop(daemon);
}

/// What the chat is left holding: every message Klaŭdo sent, in the order it sent them,
/// carrying its last rewrite, without the ones it took back. Each is the sound it
/// arrived with and its body under the head.
fn holding(made: &[Call]) -> Vec<(&'static str, String)> {
    let mut order: Vec<i64> = Vec::new();
    let mut held: HashMap<i64, (&'static str, String)> = HashMap::new();
    let body = |call: &Call| {
        call.markdown
            .split_once("\n\n")
            .expect("a head and a body")
            .1
            .to_owned()
    };
    for call in made {
        match call.label.as_str() {
            "sendRichMessage silent" | "sendRichMessage ring" => {
                let sound = if call.label.ends_with("ring") {
                    "ring"
                } else {
                    "silent"
                };
                order.push(call.id);
                held.insert(call.id, (sound, body(call)));
            }
            "editMessageText" => {
                let target = call.target.expect("a message to rewrite");
                held.get_mut(&target).expect("a message klaudo sent").1 = body(call);
            }
            "deleteMessage" => {
                let target = call.target.expect("a message to take back");
                order.retain(|held| *held != target);
            }
            _ => {}
        }
    }
    order
        .iter()
        .map(|id| held.remove(id).expect("a message"))
        .collect()
}

/// The message showing an open segment opens with the head, carries what the segment
/// has said so far, and closes with the status line: a mark, a word and the turn's
/// elapsed time.
fn showing(markdown: &str, text: &str) {
    let (title, body) = markdown.split_once("\n\n").expect("a head and a body");
    assert!(title.starts_with("**project**"), "head reads {title:?}");
    let status = if text.is_empty() {
        body
    } else {
        body.strip_prefix(text)
            .and_then(|rest| rest.strip_prefix("\n\n"))
            .expect("what was said and a status line")
    };
    let status = status.strip_prefix("✻ ").expect("the mark");
    let (word, took) = status.split_once("… ").expect("a word and an elapsed time");
    assert!(
        !word.is_empty() && word.chars().all(char::is_alphabetic),
        "status word reads {word:?}"
    );
    assert!(
        took.starts_with('(') && took.ends_with("s)"),
        "elapsed time reads {took:?}"
    );
    println!("frame:\n{markdown}");
}

/// Appends the blocks of an assistant message to the transcript at `path`, each as an
/// entry of its own, as Claude Code records them.
fn record(path: &Path, blocks: &[serde_json::Value]) {
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .expect("the transcript");
    for block in blocks {
        let entry = json!({"type": "assistant", "message": {"id": "msg", "content": [block]}});
        writeln!(file, "{entry}").expect("an entry");
    }
}
