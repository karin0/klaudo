use std::time::Duration;

use serde_json::json;

use super::{holding, record, showing};
use crate::common::{
    Call, GRACE, GROUP, collect, daemon, drained, hook, prepare, project, replying_to, report,
    wait_for, within,
};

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
            (
                "silent",
                "<blockquote expandable>think</blockquote>".to_owned()
            ),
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
        [
            (
                "silent",
                "<blockquote expandable>think</blockquote>".to_owned()
            ),
            ("ring", "done".to_owned())
        ]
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
            (
                "silent",
                "<blockquote expandable>work</blockquote>".to_owned()
            ),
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

/// A compaction is announced by a silent notice that its summary takes the place of. One
/// that fails, which only the transcript records after the entry of its `/compact`, rings
/// with Claude Code's error in place of the notice, while the output of another command
/// leaves it running. One that the session moves on from without a summary, such as one
/// cancelled in the terminal, or whose session ends, leaves the notice saying so.
#[test]
fn a_compaction_shows_while_it_runs_and_how_it_ended() {
    let (temporary, calls, _chat) = prepare("compacting");
    let root = temporary.path();
    let daemon = daemon(root);
    let transcript = root.join("transcript.jsonl");
    let prompt = json!({"type": "user", "message": {"role": "user", "content": "work"}});
    std::fs::write(&transcript, format!("{prompt}\n")).expect("the transcript");
    let event = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!("0123456789abcdef");
        event["cwd"] = json!(project(root));
        event["transcript_path"] = json!(transcript);
        hook(root, &event);
    };
    let noticed = || {
        let made = collect(&calls, |call| {
            call.markdown.ends_with("\n\nCompacting the conversation…")
        });
        let notice = made.last().expect("the notice").clone();
        assert_eq!(notice.label, "sendRichMessage silent");
        notice
    };

    let append = |entries: &[serde_json::Value]| {
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&transcript)
            .expect("the transcript");
        for entry in entries {
            std::io::Write::write_all(&mut file, format!("{entry}\n").as_bytes())
                .expect("an entry");
        }
    };
    let command = |uuid: &str, parent: Option<&str>, kind: &str, content: &str| json!({"type": kind, "subtype": "local_command", "uuid": uuid, "parentUuid": parent, "content": content});

    event(json!({"hook_event_name": "PreCompact", "trigger": "manual"}));
    let notice = noticed();
    append(&[
        json!({"type": "user", "uuid": "c1", "message": {"role": "user", "content": "<command-name>/compact</command-name>\n<command-message>compact</command-message>"}}),
        command("r1", None, "system", "<command-name>/rename</command-name>"),
        command(
            "r2",
            Some("r1"),
            "system",
            "<local-command-stdout>Session renamed to: x</local-command-stdout>",
        ),
    ]);
    std::thread::sleep(Duration::from_millis(1500));
    assert!(
        drained(&calls)
            .iter()
            .all(|call| call.label != "deleteMessage"),
        "the output of /rename ended the compaction"
    );
    append(&[command(
        "c2",
        Some("c1"),
        "system",
        "<local-command-stdout>Not enough messages to compact.</local-command-stdout>",
    )]);
    let made = collect(&calls, |call| call.label == "deleteMessage");
    let [failed, deleted] = &made[..] else {
        panic!("the failure made {} calls", made.len());
    };
    assert_eq!(failed.label, "sendRichMessage ring");
    assert!(
        failed
            .markdown
            .ends_with("#claude #compact #failed\n\nNot enough messages to compact\\."),
        "{:?}",
        failed.markdown
    );
    assert_eq!(deleted.target, Some(notice.id));

    event(json!({"hook_event_name": "PreCompact", "trigger": "auto"}));
    let notice = noticed();
    event(json!({"hook_event_name": "UserPromptSubmit", "prompt": "next"}));
    let made = collect(&calls, |call| call.label == "editMessageText");
    let ended = made
        .iter()
        .find(|call| call.label == "editMessageText")
        .expect("the rewritten notice");
    assert_eq!(ended.target, Some(notice.id));
    assert!(
        ended
            .markdown
            .ends_with("#compact\n\nEnded without a summary"),
        "{:?}",
        ended.markdown
    );

    event(json!({"hook_event_name": "PreCompact", "trigger": "manual"}));
    let notice = noticed();
    event(json!({"hook_event_name": "SessionEnd", "reason": "prompt_input_exit"}));
    let made = collect(&calls, |call| call.label == "editMessageText");
    let ended = made
        .iter()
        .find(|call| call.label == "editMessageText")
        .expect("the rewritten notice");
    assert_eq!(ended.target, Some(notice.id));
    drop(daemon);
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
            (
                "silent",
                "<blockquote expandable>run the tests</blockquote>"
            ),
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
            ("silent", "<blockquote expandable>find the bug</blockquote>"),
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
            (
                "silent",
                "<blockquote expandable>go</blockquote>".to_owned()
            ),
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
            (
                "silent",
                "<blockquote expandable>go</blockquote>".to_owned()
            ),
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
            ("silent", "<blockquote expandable>check it</blockquote>"),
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
            (
                "silent",
                "<blockquote expandable>say it</blockquote>".to_owned()
            ),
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
            ("silent", "<blockquote expandable>go</blockquote>"),
            // The flush that lost the race is written into the message it belongs to, and
            // so is the outcome of a call that reported after that message went out.
            ("silent", "on it now\n\n● **Bash**  `cargo test` **30ms**"),
            ("ring", "done"),
        ]
        .map(|(sound, body)| (sound, body.to_owned()))
    );
    drop(daemon);
}
