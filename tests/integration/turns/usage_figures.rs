use std::io::Write;
use std::time::{Duration, Instant};

use serde_json::json;

use super::showing;
use crate::common::{Call, OWNER, collect, daemon, hook, now, prepare, project, status};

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
