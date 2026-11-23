use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::json;

use crate::common::{
    Call, GRACE, GROUP, OWNER, collect, daemon, drained, hook, klaudo, now, prepare, project,
    replying_to, report, status, wait_for, within,
};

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
            ("silent", ">what does it do".to_owned()),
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
        "**project** `01234567`\n\n>what does it do"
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
            ("silent", ">first ask".to_owned()),
            ("silent", ">second ask".to_owned()),
            ("ring", "one".to_owned()),
            ("ring", "two".to_owned()),
        ]
    );
    let sent: Vec<&Call> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage "))
        .collect();
    // A queued prompt has no turn yet, so its head addresses the session alone.
    assert_eq!(sent[1].markdown, "**project** `fedcba98`\n\n>second ask");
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

/// A turn that has said nothing is already on screen, so the minutes it spends thinking
/// or in tool calls read as the status line's own clock.
#[test]
fn a_turn_is_on_screen_before_it_has_said_anything() {
    let (temporary, calls, _chat) = prepare("waiting");
    let root = temporary.path();
    let daemon = daemon(root);

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "0123456789abcdef",
            "cwd": project(root),
            "prompt": "what does it do",
        }),
    );

    let made = collect(&calls, |call| call.markdown.contains('✻'));
    showing(&made.last().expect("a live message").markdown, "");
    drop(daemon);
}

/// A running turn shows its session typing, again before the five seconds Telegram shows
/// each action for run out and as soon as a message it posts has cleared the last one,
/// except while a dialog waits on the user, and stops with the turn.
#[test]
fn a_running_turn_shows_its_session_typing() {
    let (temporary, calls, chat) = prepare("typing");
    let root = temporary.path();
    let daemon = daemon(root);
    let send = |mut event: serde_json::Value| {
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        hook(root, &event);
    };
    let shown = |count: usize| {
        wait_for(|| chat.actions().len() >= count, "no chat action arrived");
    };
    // Past the gap between two actions, with a margin for a busy machine.
    let lapse = Duration::from_secs(5);

    send(json!({"hook_event_name": "UserPromptSubmit", "prompt": "what does it do"}));
    shown(2);
    let actions = chat.actions();
    assert_eq!(
        actions[0].1,
        json!({"chat_id": GROUP, "action": "typing"}),
        "the first action"
    );
    let gap = actions[1].0 - actions[0].0;
    assert!(gap < lapse, "two actions came {gap:?} apart");
    let made = collect(&calls, |call| call.markdown.contains('✻'));
    let live = made.last().expect("a live message").arrived;
    assert!(
        chat.actions()
            .iter()
            .any(|(at, _)| *at >= live && *at - live < Duration::from_millis(500)),
        "no action followed the live message"
    );

    send(json!({"hook_event_name": "Notification", "message": "Claude needs your permission"}));
    std::thread::sleep(GRACE);
    let paused = chat.actions().len();
    std::thread::sleep(lapse);
    assert_eq!(
        chat.actions().len(),
        paused,
        "typing went on behind a dialog"
    );

    send(
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
        "tool_input": {"command": "true"}}),
    );
    shown(paused + 1);

    send(json!({"hook_event_name": "Stop", "last_assistant_message": "done"}));
    std::thread::sleep(GRACE);
    let stopped = chat.actions().len();
    std::thread::sleep(lapse);
    assert_eq!(
        chat.actions().len(),
        stopped,
        "typing went on after the turn"
    );
    drop(daemon);
}

/// The figures that close an answer are under the status line while the turn runs, as
/// the session last reported them.
#[test]
fn a_running_turn_shows_the_status_line_figures() {
    let (temporary, calls, _chat) = prepare("figures");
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

    status(
        root,
        &json!({
            "session_id": session,
            "context_window": {
                "context_window_size": 1_000_000,
                "current_usage": {
                    "input_tokens": 2,
                    "output_tokens": 126,
                    "cache_creation_input_tokens": 19957,
                    "cache_read_input_tokens": 25597,
                },
                "used_percentage": 5,
            },
        }),
    );
    let made = collect(&calls, |call| call.markdown.ends_with("`45.6k/1m`"));
    let live = &made.last().expect("a live message").markdown;
    let shown = live
        .strip_suffix("\n\n`45.6k/1m`")
        .expect("the figures under the status line");
    showing(shown, "");
    drop(daemon);
}

/// A turn long enough to be watched puts a message up and rewrites it as it goes. The
/// segment that finishes there keeps that message, and the one the answer repeats is
/// taken back, so nothing the chat holds is said twice.
#[test]
fn a_segment_watched_while_it_ran_finishes_in_the_message_it_was_watched_in() {
    let (temporary, calls, _chat) = prepare("watched");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "think"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "half "}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 1, "delta": "a thought"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "done"}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
    ];
    let last = turn.len() - 1;
    for (step, mut event) in turn.into_iter().enumerate() {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        if step < last {
            // Longer than the gap the daemon leaves between two rewrites, so every
            // step of the turn is one the chat was shown.
            std::thread::sleep(Duration::from_millis(3200));
        }
    }

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">think".to_owned()),
            ("silent", "half a thought".to_owned()),
            ("ring", "done".to_owned()),
        ]
    );
    let counted = |label: &str| made.iter().filter(|call| call.label == label).count();
    assert_eq!(
        counted("sendRichMessage silent"),
        // The prompt, then one message per segment, each of them watched before it was
        // finished rather than sent again once it was.
        3,
        "the chat took {:?}",
        made.iter().map(|call| &call.label).collect::<Vec<_>>()
    );
    assert_eq!(
        counted("deleteMessage"),
        1,
        "the last segment's message goes"
    );
    drop(daemon);
}

/// A final message arrives milliseconds before its `Stop`, so the message showing the
/// turn keeps its status line until the answer replaces it.
#[test]
fn an_answer_arriving_with_its_stop_is_shown_once() {
    let (temporary, calls, _chat) = prepare("answered");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "think"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "done"}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
    ];
    for (step, mut event) in turn.into_iter().enumerate() {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        if step == 0 {
            // Long enough for the message showing the turn to be up.
            std::thread::sleep(Duration::from_millis(3200));
        }
    }

    let made = collect(&calls, |call| call.label == "deleteMessage");
    let rewrites: Vec<_> = made
        .iter()
        .filter(|call| call.label == "editMessageText")
        .map(|call| &call.markdown)
        .collect();
    assert!(
        rewrites.is_empty(),
        "the live message was rewritten with {rewrites:?}"
    );
    assert_eq!(
        holding(&made),
        [("silent", ">think".to_owned()), ("ring", "done".to_owned())]
    );
    drop(daemon);
}

/// A compaction Claude Code started mid-turn is a quiet note in that turn, and a
/// `/compact` rings as the answer to it, both quoting the summary and its reasoning, and
/// each is kept whole in the session's file of compactions.
#[test]
fn a_compaction_reports_its_summary() {
    let (temporary, calls, _chat) = prepare("compacted");
    let root = temporary.path();
    let daemon = daemon(root);
    let summary = "<analysis>\nwhy\n</analysis>\n\n<summary>\nall of it\n</summary>";

    let events = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "work"}),
        json!({"hook_event_name": "PostCompact", "trigger": "auto", "compact_summary": summary}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
        json!({"hook_event_name": "PostCompact", "trigger": "manual", "compact_summary": summary}),
    ];
    for mut event in events {
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        hook(root, &event);
    }

    let made = collect(&calls, |call| {
        call.label == "sendRichMessage ring" && call.markdown.contains("#compact")
    });
    let quoted = "<blockquote expandable>all of it<cite>summary</cite></blockquote>\n\n\
                  <blockquote expandable>why<cite>analysis</cite></blockquote>"
        .to_owned();
    assert_eq!(
        holding(&made),
        [
            ("silent", ">work".to_owned()),
            ("silent", quoted.clone()),
            ("ring", "done".to_owned()),
            ("ring", quoted),
        ]
    );
    drop(daemon);
    let kept =
        std::fs::read_to_string(root.join("state/klaudo/compactions/0123456789abcdef.jsonl"))
            .expect("the kept compactions");
    let kept: Vec<_> = kept
        .lines()
        .map(|line| {
            let compaction: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
            assert!(compaction["time"].is_u64(), "{compaction}");
            (
                compaction["trigger"].clone(),
                compaction["compact_summary"].clone(),
            )
        })
        .collect();
    assert_eq!(
        kept,
        [
            (json!("auto"), json!(summary)),
            (json!("manual"), json!(summary))
        ]
    );
}

/// A run of tool calls stands under the words that introduce it, so a turn that talked,
/// worked, talked and worked again leaves two messages ahead of its answer.
#[test]
fn a_run_of_tool_calls_stands_under_the_words_that_introduce_it() {
    let (temporary, calls, _chat) = prepare("tools");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "run the tests"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "on it"}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
               "tool_input": {"command": "cargo test"}}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t2", "tool_name": "Read",
               "tool_input": {"file_path": "/src/listen.rs"}, "agent_type": "Explore"}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t2", "tool_name": "Read",
               "duration_ms": 12, "tool_response": {"file": {"numLines": 120}}}),
        json!({"hook_event_name": "PostToolUseFailure", "tool_use_id": "t1", "tool_name": "Bash",
               "duration_ms": 4187, "error": "Exit code 1\nassertion failed"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "one test fails"}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t3", "tool_name": "Edit",
               "tool_input": {"file_path": "/src/hook.rs"}}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t3", "tool_name": "Edit",
               "duration_ms": 20,
               "tool_response": {"structuredPatch": [{"lines": ["-a", "+b"]}]}}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t4",
               "tool_name": "mcp__telegram__history", "tool_input": {"chat": "x"}}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t4",
               "tool_name": "mcp__telegram__history", "duration_ms": 30,
               "tool_response": [{"type": "text", "text": "one\n\ntwo"}]}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m3", "index": 0, "delta": "fixed"}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "fixed"}),
    ];
    for mut event in turn {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        // What a turn says after a run of tool calls arrives once those calls have run,
        // which is far longer than the wait a call is filed after.
        std::thread::sleep(Duration::from_millis(400));
    }

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">run the tests"),
            (
                "silent",
                "on it\n\n\
                 × **Bash**  `cargo test` **4s**  \n⎿ `Exit code 1`  \n\
                 ● [Explore] **Read**  `/src/listen.rs` **12ms**  \n⎿ 120 lines"
            ),
            (
                "silent",
                "one test fails\n\n\
                 ● **Edit**  `/src/hook.rs` **20ms**  \n⎿ \\+1 −1  \n\
                 ● **mcp\\_\\_telegram\\_\\_history** **30ms**  \n\
                 ⎿ `{\"chat\":\"x\"}`  \n⎿ `one`  \n`two`"
            ),
            ("ring", "fixed"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    let sent: Vec<&Call> = made
        .iter()
        .filter(|call| call.label.starts_with("sendRichMessage "))
        .collect();
    assert!(
        sent[1].markdown.starts_with("**project** `01234567/"),
        "the run's head reads {:?}",
        sent[1].markdown
    );
    assert_eq!(
        sent[1].reply,
        replying_to(sent[0].id),
        "the run threads under the prompt"
    );
    drop(daemon);
}

/// Narration fires no hook, and Claude Code writes it to the transcript ahead of the tool
/// call it introduces, about a tenth of a second after `PreToolUse` and at times seconds
/// after, so the chat shows it above that call as the words of a message.
#[test]
fn narration_stands_above_the_tool_call_it_introduces() {
    let (temporary, calls, _chat) = prepare("narration");
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    let send = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        event["transcript_path"] = json!(transcript);
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(400));
    };
    let read = |call: &str, narration: &str, path: &str| {
        send(json!({"hook_event_name": "PreToolUse", "tool_use_id": call,
                    "tool_name": "Read", "tool_input": {"file_path": path}}));
        record(
            &transcript,
            &[
                json!({"type": "thinking", "thinking": "", "signature": "r"}),
                json!({"type": "thinking", "thinking": narration, "signature": "n"}),
                json!({"type": "tool_use", "id": call, "name": "Read", "input": {"file_path": path}}),
            ],
        );
        send(
            json!({"hook_event_name": "PostToolUse", "tool_use_id": call,
                    "tool_name": "Read", "duration_ms": 12,
                    "tool_response": {"file": {"numLines": 120}}}),
        );
    };

    send(json!({"hook_event_name": "UserPromptSubmit", "prompt": "find the bug"}));
    read("t1", "I start from `main`.\n\n", "/src/main.rs");
    read("t2", "It calls `listen`.", "/src/listen.rs");
    send(json!({"hook_event_name": "Stop", "last_assistant_message": "found"}));

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">find the bug"),
            (
                "silent",
                "I start from `main`.\n\n● **Read**  `/src/main.rs` **12ms**  \n⎿ 120 lines"
            ),
            (
                "silent",
                "It calls `listen`.\n\n● **Read**  `/src/listen.rs` **12ms**  \n⎿ 120 lines"
            ),
            ("ring", "found"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    drop(daemon);
}

/// `PostToolUse` carries the tool's whole output, which can run to megabytes, and the
/// call still shows as finished.
#[test]
fn a_call_with_a_large_output_still_finishes() {
    let (temporary, calls, _chat) = prepare("large");
    let root = temporary.path();
    let daemon = daemon(root);

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "read it"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "reading"}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Read",
               "tool_input": {"file_path": "/big"}}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "tool_name": "Read",
               "duration_ms": 30, "tool_response": {"content": "x".repeat(4 << 20)}}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "done"}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
    ];
    for mut event in turn {
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(400));
    }

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">read it"),
            ("silent", "reading\n\n● **Read**  `/big` **30ms**"),
            ("ring", "done"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    drop(daemon);
}

/// A run that would not fit under the words introducing it leaves them their message
/// and goes on in one of its own.
#[test]
fn a_run_outgrowing_the_words_it_follows_goes_on_in_its_own_message() {
    let (temporary, calls, _chat) = prepare("parted");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";
    let long = "x".repeat(32_000);

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": long}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
               "tool_input": {"command": "cargo test"}}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "duration_ms": 30}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t2", "tool_name": "Bash",
               "tool_input": {"command": "cargo build"}}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t2", "duration_ms": 40}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "done"}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
    ];
    for mut event in turn {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(400));
    }

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">go".to_owned()),
            ("silent", long.clone()),
            (
                "silent",
                "● **Bash**  `cargo test` **30ms**  \n● **Bash**  `cargo build` **40ms**"
                    .to_owned()
            ),
            ("ring", "done".to_owned()),
        ]
    );
    drop(daemon);
}

/// An assistant message's last flush reaches the daemon after the hook of the tool
/// call that message ends with, so the words introducing a call are announced after it.
/// They belong above it in the chat all the same, as the transcript records them.
#[test]
fn a_call_announced_before_the_words_that_introduce_it_still_follows_them() {
    let (temporary, calls, _chat) = prepare("settling");
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    let send = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        event["transcript_path"] = json!(transcript);
        hook(root, &event);
    };

    send(json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}));
    send(
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
                "tool_input": {"command": "cargo test"}}),
    );
    // The flush of the message that ends with that call, a few milliseconds behind.
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0,
                "delta": "let me check"}),
    );
    std::thread::sleep(Duration::from_millis(300));
    record(
        &transcript,
        &[
            json!({"type": "text", "text": "let me check"}),
            json!({"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}}),
        ],
    );
    send(json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "duration_ms": 30}));
    std::thread::sleep(Duration::from_millis(600));
    send(json!({"hook_event_name": "Stop", "last_assistant_message": "checked"}));

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">go".to_owned()),
            (
                "silent",
                "let me check\n\n● **Bash**  `cargo test` **30ms**".to_owned()
            ),
            ("ring", "checked".to_owned()),
        ]
    );
    drop(daemon);
}

/// A session started with `--no-session-persistence` writes no transcript, though its
/// hooks name one, so its words and calls join the turn as the hooks report them.
#[test]
fn a_session_writing_no_transcript_shows_its_turn_as_the_hooks_report_it() {
    untranscribed("unwritten", false, true);
}

/// Resumed without a fork, such a session names the transcript of the session it resumed,
/// which it leaves as it was.
#[test]
fn a_resumed_session_writing_no_transcript_shows_its_turn_as_the_hooks_report_it() {
    untranscribed("unappended", true, true);
}

/// What the transcript of a session never records joins the turn when it ends, as the
/// hooks reported it.
#[test]
fn what_the_transcript_never_records_joins_the_turn_at_its_end() {
    untranscribed("unrecorded", true, false);
}

/// A turn whose transcript records nothing, of a session whose command line carries
/// `--no-session-persistence` when `flagged`, which shows the turn as it runs.
fn untranscribed(name: &str, written: bool, flagged: bool) {
    let (temporary, calls, _chat) = prepare(name);
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    if written {
        std::fs::write(&transcript, "").expect("the transcript");
    }
    let send = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        event["transcript_path"] = json!(transcript);
        // The hook's parent stands for the session.
        let mut session = within(root, "sh");
        session.args(["-c", "\"$0\"; :", env!("CARGO_BIN_EXE_klaudo")]);
        if flagged {
            session.arg("--no-session-persistence");
        }
        report(session, &event);
        std::thread::sleep(Duration::from_millis(400));
    };

    send(json!({"hook_event_name": "UserPromptSubmit", "prompt": "check it"}));
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "checking"}),
    );
    send(
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
                "tool_input": {"command": "cargo test"}}),
    );
    send(json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "duration_ms": 30}));
    send(
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "fine"}),
    );
    let mut made = if flagged {
        collect(&calls, |call| call.markdown.contains("**Bash**"))
    } else {
        drained(&calls)
    };
    assert_eq!(
        made.iter().any(|call| call.markdown.contains("**Bash**")),
        flagged,
        "whether the call shows before the turn ends"
    );
    send(json!({"hook_event_name": "Stop", "last_assistant_message": "fine"}));

    made.extend(collect(&calls, |call| call.label == "sendRichMessage ring"));
    assert_eq!(
        holding(&made),
        [
            ("silent", ">check it"),
            ("silent", "checking\n\n● **Bash**  `cargo test` **30ms**"),
            ("ring", "fine"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    drop(daemon);
}

/// The three hook processes run at once, so a delta can land after the `Stop` of its own
/// turn. Opening a second turn for it would leave a draft beside the answer showing
/// something else, and carrying the status line under it.
#[test]
fn a_delta_landing_after_its_stop_opens_no_second_turn() {
    let (temporary, calls, _chat) = prepare("straggler");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";
    let prompt = "aaaaaaaa-1111";

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "say it", "prompt_id": prompt}),
        json!({"hook_event_name": "MessageDisplay", "prompt_id": prompt, "message_id": "m1", "index": 0, "delta": "said"}),
        json!({"hook_event_name": "Stop", "prompt_id": prompt, "last_assistant_message": "said it"}),
        json!({"hook_event_name": "MessageDisplay", "prompt_id": prompt, "message_id": "m1", "index": 1, "delta": " it"}),
    ];
    for mut event in turn {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(400));
    }

    // Long enough for the message the turn the straggler would have opened puts up.
    std::thread::sleep(Duration::from_millis(600));
    assert_eq!(
        holding(&drained(&calls)),
        [
            ("silent", ">say it".to_owned()),
            ("ring", "said it".to_owned()),
        ],
        "the answer is the last thing the turn says"
    );
    drop(daemon);
}

/// A session killed mid-turn sends no event again, and the daemon still finds it gone:
/// the message that showed the turn running is rewritten to what the turn said.
#[test]
fn a_turn_whose_session_was_killed_stops_reading_as_running() {
    let (temporary, calls, _chat) = prepare("killed");
    let root = temporary.path();
    let daemon = daemon(root);

    // Each hook's parent is the session, and every one of these shells exits once its
    // hook has.
    for event in [
        json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": "0123456789abcdef",
            "cwd": project(root),
            "prompt": "what does it do",
        }),
        json!({
            "hook_event_name": "MessageDisplay",
            "session_id": "0123456789abcdef",
            "message_id": "m1",
            "index": 0,
            "delta": "said before dying",
        }),
    ] {
        let mut passing = within(root, "sh");
        passing.args(["-c", "\"$0\"; true", env!("CARGO_BIN_EXE_klaudo")]);
        report(passing, &event);
    }

    let made = collect(&calls, |call| {
        call.label == "editMessageText" && !call.markdown.contains('✻')
    });
    let held = holding(&made);
    assert!(
        held.iter().any(|(_, body)| body == "said before dying"),
        "the chat holds {held:?}"
    );
    assert!(
        held.iter().all(|(_, body)| !body.contains('✻')),
        "the chat holds {held:?}"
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

/// The directory the sessions of a test run in, listed in `CHAT_PROJECTS`, so their
/// turns go to the group and their heads read `project`.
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

/// The last answer with how long ago each figure was reported left out, which is as long
/// as the test took getting there.
fn ageless(made: &[Call]) -> String {
    let answer = &made.last().expect("the answer").markdown;
    let (said, reported) = answer.rsplit_once('\n').expect("a line of ages");
    let ages: Vec<String> = reported
        .strip_prefix("reported: ")
        .expect("the ages")
        .split(", ")
        .map(|age| {
            let (figure, ago) = age.split_once(' ').expect("a figure and its age");
            let amount = ago.strip_suffix(" ago").expect("an age");
            assert!(
                amount.len() > 1
                    && amount[..amount.len() - 1]
                        .bytes()
                        .all(|b| b.is_ascii_digit())
            );
            format!("{figure} <ago>")
        })
        .collect();
    format!("{said}\nreported: {}", ages.join(", "))
}

/// `/usage` answers from what the status lines last reported: the plan's limits from any
/// session, and the context of the session a message would reach, under that session's
/// head.
#[test]
fn usage_is_answered_from_the_status_lines() {
    let (temporary, calls, chat) = prepare("status");
    let root = temporary.path();
    let daemon = daemon(root);

    // No session is here to go with the limits.
    chat.says(OWNER, OWNER, "/usage");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let unreported = made.last().expect("the answer");
    assert_eq!(unreported.markdown, "limits: not reported yet");
    assert_eq!(unreported.reply["message_id"], 9000);

    std::fs::create_dir(root.join("a")).expect("a project");
    for session in ["aaaaaaaa", "bbbbbbbb"] {
        hook(
            root,
            &json!({"hook_event_name": "SessionStart", "session_id": session, "cwd": root.join("a")}),
        );
    }

    let now = now();
    status(
        root,
        &json!({
            "session_id": "aaaaaaaa",
            "context_window": {
                "context_window_size": 1_000_000,
                "current_usage": {
                    "input_tokens": 2,
                    "output_tokens": 126,
                    "cache_creation_input_tokens": 19957,
                    "cache_read_input_tokens": 25597,
                },
                "used_percentage": 5,
            },
            "rate_limits": {
                "five_hour": {"used_percentage": 1, "resets_at": now + 3 * 3600 + 29 * 60 + 30},
                "seven_day": {"used_percentage": 56.4, "resets_at": now + 62 * 3600 + 30},
            },
        }),
    );
    status(
        root,
        &json!({
            "session_id": "bbbbbbbb",
            "model": {"display_name": "Opus 5.5"},
            "effort": {"level": "high"},
            "context_window": {
                "context_window_size": 200_000,
                "current_usage": null,
                "used_percentage": null,
            },
        }),
    );

    // Unaddressed, it reaches the most recent session.
    chat.says(OWNER, OWNER, "/usage");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let bar = |bar| format!("<code>{bar}</code>  ");
    let limits = limits(now);
    assert_eq!(
        ageless(&made),
        format!(
            "<b>a</b> <code>bbbbbbbb</code>\nmodel: Opus 5.5 high\ncontext: nothing has been sent yet\n{limits}"
        )
    );
    chat.replies(
        OWNER,
        OWNER,
        "/usage@klaudo_bot",
        &json!({
            "text": "a bbbbbbbb\n\ncontext: nothing has been sent yet",
            "entities": [{"type": "bold", "offset": 0, "length": 1}, {"type": "code", "offset": 2, "length": 8}],
        }),
    );
    let made = collect(&calls, |call| call.label == "sendMessage");
    assert!(
        ageless(&made).starts_with("<b>a</b> <code>bbbbbbbb</code>"),
        "an answer is addressed like any message"
    );
    chat.replies(
        OWNER,
        OWNER,
        "/usage",
        &json!({"rich_message": {"blocks": [
            {"type": "paragraph", "text": [{"type": "code", "text": "aaaaaaaa"}]},
        ]}}),
    );
    let made = collect(&calls, |call| call.label == "sendMessage");
    assert_eq!(
        ageless(&made),
        format!(
            "<b>a</b> <code>aaaaaaaa</code>\n{}context 5%, 45.6k of 1m\n{limits}",
            bar("▌░░░░░░░░░")
        )
    );

    drop(daemon);
}

/// The answer that closes a turn ends with what `/usage` answers, in one line of the
/// figures the status lines reported so far, whichever session reported the limits. The
/// log records the limits and the size of a context window whenever they change.
#[test]
fn a_turn_ends_with_a_status_line() {
    let (temporary, calls, _chat) = prepare("line");
    let root = temporary.path();
    let daemon = daemon(root);
    let turn = |prompt: &str, line: &str| {
        for mut event in [
            json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}),
            json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
        ] {
            event["prompt_id"] = json!(prompt);
            event["session_id"] = json!("aaaaaaaa");
            event["cwd"] = json!(root);
            hook(root, &event);
        }
        let made = collect(&calls, |call| call.label == "sendRichMessage ring");
        let answer = &made.last().expect("the answer").markdown;
        assert!(answer.ends_with(line), "{answer}");
    };

    turn("p1", "done");
    let now = now();
    let (five, seven) = (now + 3 * 3600 + 29 * 60 + 30, now + 62 * 3600 + 30);
    // A program of its own reports the limits of a session the daemon never heard of.
    let limits = |five_used: f64, five_resets: u64, seven_used: f64| {
        status(
            root,
            &json!({
                "session_id": "bbbbbbbb",
                "rate_limits": {
                    "five_hour": {"used_percentage": five_used, "resets_at": five_resets},
                    "seven_day": {"used_percentage": seven_used, "resets_at": seven},
                },
            }),
        );
    };
    limits(1.0, five, 56.4);
    turn("p2", "done\n\n`1% 3h30m · 56% 2d14h`");
    status(
        root,
        &json!({
            "session_id": "aaaaaaaa",
            "context_window": {
                "context_window_size": 1_000_000,
                "current_usage": {
                    "input_tokens": 2,
                    "output_tokens": 126,
                    "cache_creation_input_tokens": 19957,
                    "cache_read_input_tokens": 25597,
                },
                "used_percentage": 5,
            },
            "rate_limits": {
                "five_hour": {"used_percentage": 1.2, "resets_at": five},
                "seven_day": {"used_percentage": 56.3, "resets_at": seven},
            },
        }),
    );
    turn("p3", "done\n\n`1% 3h30m · 56% 2d14h`\\\n`45.6k/1m`");
    status(
        root,
        &json!({
            "session_id": "aaaaaaaa",
            "context_window": {"context_window_size": 1_000_000},
            "rate_limits": {
                "five_hour": {"used_percentage": 1.2, "resets_at": five},
                "seven_day": {"used_percentage": 57, "resets_at": seven},
            },
        }),
    );
    // Limits a later status line leaves out are still the ones reported last.
    status(root, &json!({"session_id": "aaaaaaaa"}));
    turn("p4", "done\n\n`1% 3h30m · 57% 2d14h`");
    // An idle session redraws its status line with the limits of its last call.
    limits(0.8, five, 50.0);
    limits(90.0, now + 29 * 60 + 30, 50.0);
    turn("p5", "done\n\n`1% 3h30m · 57% 2d14h`");
    limits(0.0, five + 5 * 3600, 8.0);
    turn("p6", "done\n\n`0% 8h30m · 8% 2d14h`");
    drop(daemon);
    let log = std::fs::read_to_string(root.join("log.txt")).expect("the log");
    let logged: Vec<&str> = log
        .lines()
        .filter_map(|line| Some(line.split_once("listen::usage > ")?.1))
        .collect();
    assert_eq!(
        logged,
        [
            format!("limits: 5-hour 1% until {five}, 7-day 56.4% until {seven}"),
            format!("limits: 5-hour 1.2% until {five}, 7-day 56.3% until {seven}"),
            "context aaaaaaaa: 1000000".to_owned(),
            format!("limits: 5-hour 1.2% until {five}, 7-day 57% until {seven}"),
            format!(
                "limits: 5-hour 0% until {}, 7-day 8% until {seven}",
                five + 5 * 3600
            ),
        ]
    );
}

/// The figures end with the model and the effort the session's status line last
/// reported. A model that takes no effort reports none.
#[test]
fn a_turn_ends_with_the_model_and_effort_of_its_session() {
    let (temporary, calls, _chat) = prepare("model");
    let root = temporary.path();
    let daemon = daemon(root);
    for (prompt, reported, line) in [
        (
            "p1",
            json!({
                "model": {"display_name": "Opus 5.5"},
                "effort": {"level": "high"},
                "context_window": {
                    "context_window_size": 1_000_000,
                    "current_usage": {
                        "input_tokens": 45_600,
                        "cache_creation_input_tokens": 0,
                        "cache_read_input_tokens": 0,
                    },
                    "used_percentage": 5,
                },
            }),
            "done\n\n`45.6k/1m · Opus 5.5 high`",
        ),
        (
            "p2",
            json!({"model": {"display_name": "Haiku 4.5"}}),
            "done\n\n`45.6k/1m · Haiku 4.5`",
        ),
    ] {
        let mut prompted = json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"});
        let mut stopped = json!({"hook_event_name": "Stop", "last_assistant_message": "done"});
        let mut reported = reported;
        for event in [&mut prompted, &mut reported, &mut stopped] {
            event["prompt_id"] = json!(prompt);
            event["session_id"] = json!("aaaaaaaa");
            event["cwd"] = json!(root);
        }
        hook(root, &prompted);
        status(root, &reported);
        hook(root, &stopped);
        let made = collect(&calls, |call| call.label == "sendRichMessage ring");
        let answer = &made.last().expect("the answer").markdown;
        assert!(answer.ends_with(line), "{answer}");
    }
    drop(daemon);
}

/// A session that draws no status line has its context counted from the latest call its
/// transcript shows, from where the transcript ended when the daemon first heard of it,
/// and the answer shows how much of the turn's first call came from the cache and what
/// the session's calls cost at list prices, once the transcript records the turn's end.
#[test]
fn a_session_without_a_status_line_counts_its_context_from_its_transcript() {
    let (temporary, calls, chat) = prepare("counted");
    let root = temporary.path();
    let daemon = daemon(root);
    std::fs::create_dir(root.join("a")).expect("a project");
    let transcript = root.join("transcript.jsonl");
    let said = |cached: u64| {
        json!({"type": "assistant", "message": {"model": "claude-opus-5-5", "usage": {
            "input_tokens": 2, "cache_creation_input_tokens": 98,
            "cache_read_input_tokens": cached, "output_tokens": 459,
        }}})
    };
    std::fs::write(&transcript, format!("{}\n", said(999_000))).expect("the transcript");
    let event = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("aaaaaaaa");
        event["cwd"] = json!(root.join("a"));
        event["prompt_id"] = json!("p1");
        event["transcript_path"] = json!(transcript);
        event
    };

    hook(
        root,
        &event(json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"})),
    );
    chat.says(OWNER, OWNER, "/usage");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let answer = &made.last().expect("the answer").markdown;
    assert!(
        answer.ends_with("\ncontext: not reported yet\nlimits: not reported yet"),
        "{answer}"
    );

    // Claude Code writes the turn's last call only once the Stop hooks have run, along
    // with the end of the turn.
    hook(
        root,
        &event(json!({"hook_event_name": "Stop", "last_assistant_message": "done"})),
    );
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .expect("the transcript");
    writeln!(file, "{}", said(167_000)).expect("a call");
    writeln!(
        file,
        "{}",
        json!({"type": "system", "subtype": "stop_hook_summary"})
    )
    .expect("the end of the turn");
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let answer = &made.last().expect("the answer").markdown;
    assert!(
        answer.ends_with("done\n\n`$0.04`\\\n`167.1k 99%`"),
        "{answer}"
    );

    chat.says(OWNER, OWNER, "/usage");
    let made = collect(&calls, |call| call.label == "sendMessage");
    let answer = &made.last().expect("the answer").markdown;
    assert!(
        answer.ends_with("\ncontext: 167.1k, from the transcript\nlimits: not reported yet"),
        "{answer}"
    );
    drop(daemon);
}

/// The answer closing a turn waits for the transcript to record the turn's end, and goes
/// up without it once the session starts another turn or the wait runs out.
#[test]
fn an_answer_goes_up_without_the_end_of_its_turn_in_time() {
    let (temporary, calls, _chat) = prepare("unclosed");
    let root = temporary.path();
    let daemon = daemon(root);
    std::fs::create_dir(root.join("a")).expect("a project");
    let transcript = root.join("transcript.jsonl");
    std::fs::write(&transcript, "").expect("the transcript");
    let event = |prompt: &str, event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("aaaaaaaa");
        event["cwd"] = json!(root.join("a"));
        event["prompt_id"] = json!(prompt);
        event["transcript_path"] = json!(transcript);
        event
    };
    let stop = |prompt| {
        hook(
            root,
            &event(
                prompt,
                json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
            ),
        );
        Instant::now()
    };
    let answered = || {
        let ring = |call: &Call| call.label == "sendRichMessage ring";
        let made = collect(&calls, ring);
        made.into_iter().rfind(ring).expect("the answer").markdown
    };

    hook(
        root,
        &event(
            "p1",
            json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}),
        ),
    );
    // The daemon reads a transcript from where it ended when the daemon heard of the
    // session, which it has once it posts the prompt.
    collect(&calls, |call| call.label == "sendRichMessage silent");
    let call = json!({"type": "assistant", "message": {"model": "claude-opus-5-5", "usage": {
        "input_tokens": 2, "cache_creation_input_tokens": 98,
        "cache_read_input_tokens": 999_000, "output_tokens": 459,
    }}});
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .expect("the transcript");
    writeln!(file, "{call}").expect("a call");
    let stopped = stop("p1");
    hook(
        root,
        &event(
            "p2",
            json!({"hook_event_name": "UserPromptSubmit", "prompt": "on"}),
        ),
    );
    let answer = answered();
    assert!(
        answer.ends_with("done\n\n`$0.21`\\\n`999.1k 99%`"),
        "{answer}"
    );
    assert!(
        stopped.elapsed() < Duration::from_secs(1),
        "{:?}",
        stopped.elapsed()
    );

    let stopped = stop("p2");
    let answer = answered();
    assert!(answer.ends_with("done\n\n`$0.21`\\\n`999.1k`"), "{answer}");
    assert!(
        stopped.elapsed() >= Duration::from_secs(2),
        "{:?}",
        stopped.elapsed()
    );
    drop(daemon);
}

/// The limits `usage_is_answered_from_the_status_lines` reports at `now`, as the answer
/// writes them.
fn limits(now: u64) -> String {
    let bar = |bar| format!("<code>{bar}</code>  ");
    let resets = |unix: u64, left| {
        format!(
            "resets in {left}\n{}\
             <tg-time unix=\"{unix}\" format=\"wDt\">{} UTC</tg-time>",
            "\u{2002}".repeat(12) + "  ",
            clock(unix)
        )
    };
    let (five, seven) = (now + 3 * 3600 + 29 * 60 + 30, now + 62 * 3600 + 30);
    format!(
        "{}5-hour 1%, {}\n{}7-day 56%, {}\n\
         reported: context <ago>, limits <ago>",
        bar("▏░░░░░░░░░"),
        resets(five, "3h 30m"),
        bar("█████▋░░░░"),
        resets(seven, "2d 14h"),
    )
}

/// The time of day of a Unix time, in UTC.
fn clock(unix: u64) -> String {
    format!("{:02}:{:02}", unix % 86400 / 3600, unix % 3600 / 60)
}

/// Files a session sends land in the thread of the turn that sent them, below what the
/// turn has said, as an album in the order they were named, and `klaudo send` exits with
/// how the uploads went.
#[test]
fn a_file_a_turn_sends_lands_in_its_thread() {
    let (temporary, calls, _chat) = prepare("file");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    hook(
        root,
        &json!({
            "hook_event_name": "UserPromptSubmit",
            "session_id": session,
            "prompt_id": "aaaaaaaa-1111",
            "cwd": project(root),
            "prompt": "show me the log",
        }),
    );
    let file = root.join("build.log");
    std::fs::write(&file, "all green").expect("the file to send");
    let other = root.join("test.log");
    std::fs::write(&other, "all passed").expect("the file to send");
    let sent = klaudo(root)
        .args(["send".as_ref(), file.as_os_str(), other.as_os_str()])
        .env("CLAUDE_CODE_SESSION_ID", session)
        .output()
        .expect("run send");
    assert!(sent.status.success(), "send failed: {sent:?}");

    let made = collect(&calls, |call| call.label.starts_with("sendMediaGroup"));
    let album = made.last().expect("the album");
    assert_eq!(album.label, "sendMediaGroup silent");
    assert_eq!(album.chat, Some(GROUP));
    assert_eq!(
        (&album.body["file0"], &album.body["file1"]),
        (&json!("all green"), &json!("all passed"))
    );
    let prompt = made
        .iter()
        .find(|call| call.label.starts_with("sendRichMessage"))
        .expect("the prompt");
    assert_eq!(album.reply, replying_to(prompt.id));
    let media = album.body["media"]
        .as_array()
        .expect("the album's documents");
    assert_eq!(
        media.iter().map(|item| &item["media"]).collect::<Vec<_>>(),
        [&json!("attach://file0"), &json!("attach://file1")]
    );
    let caption = media[0]["caption"].as_str().expect("a caption");
    assert!(
        caption.starts_with("<b>project</b> <code>01234567/aaaaaaaa</code> "),
        "the caption reads {caption:?}"
    );
    assert_eq!(media[0]["parse_mode"], json!("HTML"));
    assert_eq!(media[1].get("caption"), None);

    // A session the daemon has never heard from has no thread to post in.
    let refused = klaudo(root)
        .args(["send".as_ref(), file.as_os_str()])
        .env("CLAUDE_CODE_SESSION_ID", "ffffffff")
        .output()
        .expect("run send");
    assert!(!refused.status.success(), "send to nowhere succeeded");
    assert_eq!(
        String::from_utf8_lossy(&refused.stderr),
        "klaudo: session ffffffff has not reported to klaudo\n"
    );

    // Run outside Claude Code, it names no session, and the directory it runs in is no
    // project listed for the group, so the file goes to the user's private chat.
    let bare = klaudo(root)
        .args(["send".as_ref(), file.as_os_str()])
        .current_dir(root)
        .output()
        .expect("run send");
    assert!(bare.status.success(), "send failed: {bare:?}");
    let made = collect(&calls, |call| call.label.starts_with("sendDocument"));
    let document = made.last().expect("the file");
    assert_eq!(document.document.as_deref(), Some("all green"));
    assert_eq!(document.chat, Some(OWNER));
    assert_eq!(document.reply, json!(null));
    assert_eq!(document.markdown, "");
    drop(daemon);
}

/// A message's last flushes race the hook of the tool call that ends it, so a delta can
/// land after the daemon has already posted that message, carrying a paragraph rather
/// than a few characters. A tool reports late for the same reason, once the run holding
/// it is a message. Both belong in the message their segment became.
#[test]
fn a_flush_landing_after_its_message_was_posted_rewrites_that_message() {
    let (temporary, calls, _chat) = prepare("straggling-flush");
    let root = temporary.path();
    let daemon = daemon(root);
    let session = "0123456789abcdef";

    let turn = [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "go"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 0, "delta": "on "}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 1, "delta": "it"}),
        json!({"hook_event_name": "PreToolUse", "tool_use_id": "t1", "tool_name": "Bash",
               "tool_input": {"command": "cargo test"}}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m1", "index": 2, "delta": " now"}),
        json!({"hook_event_name": "MessageDisplay", "message_id": "m2", "index": 0, "delta": "done"}),
        json!({"hook_event_name": "PostToolUse", "tool_use_id": "t1", "duration_ms": 30}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "done"}),
    ];
    for mut event in turn {
        event["session_id"] = json!(session);
        event["cwd"] = json!(project(root));
        hook(root, &event);
        std::thread::sleep(Duration::from_millis(300));
    }

    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    assert_eq!(
        holding(&made),
        [
            ("silent", ">go"),
            // The flush that lost the race is written into the message it belongs to, and
            // so is the outcome of a call that reported after that message went out.
            ("silent", "on it now\n\n● **Bash**  `cargo test` **30ms**"),
            ("ring", "done"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    drop(daemon);
}
