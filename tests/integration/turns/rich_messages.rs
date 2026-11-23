use std::time::Duration;

use serde_json::json;

use super::record;
use crate::common::{collect, daemon, hook, prepare, project, replying_to};

/// Telegram keeps about 35000 bytes of a rich message and drops the rest unannounced,
/// so an answer longer than a rich message holds arrives whole as a markdown file.
#[test]
fn an_answer_past_a_rich_message_arrives_whole_as_a_file() {
    answer_is_filed("long", &"字".repeat(12_000));
}

/// Telegram rejects a rich message of more than 500 top-level blocks.
#[test]
fn an_answer_of_more_blocks_than_a_rich_message_holds_arrives_whole_as_a_file() {
    answer_is_filed("blocks", &vec!["p"; 501].join("\n\n"));
}

fn answer_is_filed(name: &str, answer: &str) {
    let (temporary, calls, _chat) = prepare(name);
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    for event in [
        json!({"hook_event_name": "UserPromptSubmit", "prompt_id": "fedcba9876543210", "prompt": "write it all"}),
        json!({"hook_event_name": "Stop", "prompt_id": "fedcba9876543210", "last_assistant_message": answer}),
    ] {
        let mut event = event;
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
    }

    let made = collect(&calls, |call| call.label == "sendDocument ring");
    let prompt = made
        .iter()
        .find(|call| call.label == "sendRichMessage silent")
        .expect("the prompt");
    let file = made.last().expect("the answer");
    let document = file.document.as_deref().expect("the file's text");
    assert!(document.starts_with("**project** `01234567/fedcba98`"));
    assert!(document.ends_with(&format!("#claude\n\n{answer}")));
    assert_eq!(file.body["parse_mode"], json!("HTML"));
    assert!(
        file.markdown
            .starts_with("<b>project</b> <code>01234567/fedcba98</code>"),
        "the caption carries the address a reply is routed by"
    );
    assert!(file.markdown.ends_with("#claude"));
    assert_eq!(file.reply, replying_to(prompt.id));
    drop(daemon);
}

/// A segment growing past a rich message leaves the live message as it last fitted and
/// goes as a markdown file once complete, with the deltas that arrived after its tool
/// call announced it.
#[test]
fn a_segment_past_a_rich_message_is_filed_once_complete() {
    let (temporary, calls, _chat) = prepare("filed");
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    let long = "字".repeat(12_000);
    let send = |event: serde_json::Value, pause| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["prompt_id"] = json!("fedcba9876543210");
        // A directory outside the group's project posts to the owner's chat, where the
        // live message is rewritten every three seconds.
        event["cwd"] = json!(root);
        event["transcript_path"] = json!(transcript);
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(pause));
    };

    send(
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "write it all"}),
        0,
    );
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "start"}),
        3300,
    );
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 1, "delta": long}),
        3300,
    );
    send(
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
                "tool_input": {"command": "cargo test"}}),
        0,
    );
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 2, "delta": "!"}),
        100,
    );
    record(
        &transcript,
        &[
            json!({"type": "text", "text": format!("start{long}!")}),
            json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}}),
        ],
    );
    std::thread::sleep(Duration::from_millis(400));
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "next"}),
        400,
    );
    send(
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "tool_name": "Bash",
                "duration_ms": 30}),
        400,
    );
    send(
        json!({"hook_event_name": "Stop", "last_assistant_message": "next"}),
        0,
    );

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let live = made
        .iter()
        .find(|call| call.label == "sendRichMessage silent" && call.markdown.contains("start"))
        .expect("the live message");
    assert!(
        made.iter()
            .all(|call| call.label != "editMessageText" || !call.markdown.contains('字')),
        "the live message was rewritten past what it holds"
    );
    let file = made
        .iter()
        .find(|call| call.label == "sendDocument silent")
        .expect("the file");
    let document = file.document.as_deref().expect("the file's text");
    assert!(document.ends_with(&format!("\n\nstart{long}!")));
    assert!(
        made.iter()
            .any(|call| call.label == "deleteMessage" && call.target == Some(live.id)),
        "the file takes the live message's place"
    );
    drop(daemon);
}

/// A call reporting after the turn moved on can take the message of its run past a rich
/// message, and the file it then goes as takes the message's place and is rewritten by
/// the next call reporting late.
#[test]
fn a_late_outcome_past_a_rich_message_turns_it_into_a_file() {
    let (temporary, calls, _chat) = prepare("outgrown");
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    let words = "x".repeat(31_500);
    let output = "y".repeat(1_500);
    let send = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["prompt_id"] = json!("fedcba9876543210");
        event["cwd"] = json!(project(root));
        event["transcript_path"] = json!(transcript);
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(400));
    };
    let called =
        |call: &str| json!({"type": "tool_use", "id": call, "name": "mcp__x__y", "input": {}});

    send(json!({"hook_event_name": "UserPromptSubmit", "prompt": "write it all"}));
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": words}),
    );
    for call in ["t1", "t2"] {
        send(json!({"hook_event_name": "PreToolUse", "tool_use_id": call,
                    "tool_name": "mcp__x__y", "tool_input": {}}));
    }
    record(
        &transcript,
        &[
            json!({"type": "text", "text": words}),
            called("t1"),
            called("t2"),
        ],
    );
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "next"}),
    );
    for (call, took) in [("t1", 30), ("t2", 40)] {
        send(
            json!({"hook_event_name": "PostToolUse", "tool_use_id": call,
                    "tool_name": "mcp__x__y", "duration_ms": took,
                    "tool_response": [{"type": "text", "text": output}]}),
        );
    }
    send(json!({"hook_event_name": "Stop", "last_assistant_message": "next"}));

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let sealed = made
        .iter()
        .find(|call| call.label == "sendRichMessage silent" && call.markdown.contains(&words))
        .expect("the first segment's message");
    let file = made
        .iter()
        .find(|call| call.label == "sendDocument silent")
        .expect("the file");
    assert!(
        file.document
            .as_deref()
            .expect("the file's text")
            .contains("30ms")
    );
    assert!(
        made.iter()
            .any(|call| call.label == "deleteMessage" && call.target == Some(sealed.id)),
        "the file takes the message's place"
    );
    let refiled = made
        .iter()
        .find(|call| call.label == "editMessageMedia")
        .expect("the second outcome's rewrite");
    assert_eq!(refiled.target, Some(file.id));
    assert!(
        refiled
            .document
            .as_deref()
            .expect("the rewritten file")
            .contains("40ms")
    );
    assert_eq!(refiled.body["media"]["media"], json!("attach://document"));
    drop(daemon);
}
