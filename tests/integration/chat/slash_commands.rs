use std::ops::Range;
use std::path::Path;
use std::process::Child;
use std::sync::mpsc::Receiver;

use serde_json::json;
use tempfile::TempDir;

use crate::common::{
    Call, Chat, Daemon, GRACE, GROUP, GUEST, OWNER, collect, configure, daemon, from_session,
    guested, klaudo, prepare, project, reporting_terminal, terminal, wait_for,
};

/// The commands Klaŭdo answers are listed in the command menu of each chat, for the
/// user alone.
#[test]
fn the_commands_are_listed_for_the_user_in_both_chats_and_for_each_guest_in_the_group() {
    let (temporary, _calls, chat) = prepare("commands");
    let daemon = daemon(temporary.path());

    let menus = chat.menus();
    assert!(
        menus
            .iter()
            .all(|menu| menu["commands"][0]["command"] == "new")
    );
    // With no `attach_command`, there is nothing for `/attach` to run.
    assert!(menus.iter().all(|menu| {
        !menu["commands"]
            .to_string()
            .contains(r#""command":"attach""#)
    }));
    // A guest branches a conversation as the user does.
    assert!(menus.iter().all(|menu| {
        menu["commands"]
            .to_string()
            .contains(r#""command":"branch""#)
    }));
    let scopes: Vec<_> = menus.iter().map(|menu| &menu["scope"]).collect();
    assert_eq!(
        scopes,
        [
            &json!({"type": "chat", "chat_id": OWNER}),
            &json!({"type": "chat_member", "chat_id": GROUP, "user_id": OWNER}),
            &json!({"type": "chat_member", "chat_id": GROUP, "user_id": GUEST}),
        ]
    );
    drop(daemon);
}

/// The user's menu lists the skills of `~/.claude/skills` that the user may invoke after
/// the daemon's commands, each under `Skill:` and the first sentence of its description,
/// and then Claude Code's own `code-review`, while a guest's menu lists none. A skill's
/// command is typed with the skill's name, which may hold a `-` that a bot command cannot.
#[test]
fn the_skills_are_listed_for_the_user_and_typed_by_their_names() {
    let (temporary, _calls, chat) = prepare("skills");
    let root = temporary.path();
    let skills = root.join("home/.claude/skills");
    for (dir, text) in [
        (
            "sync",
            "---\nname: sync\ndescription: Bring the issues up to date. Use it only when asked.\n---\n",
        ),
        (
            "hidden",
            "---\ndescription: Hidden.\nuser-invocable: false\n---\n",
        ),
        (
            "fewer-prompts",
            "---\ndescription: >\n  Allow the read-only\n  commands.\n---\n",
        ),
    ] {
        std::fs::create_dir_all(skills.join(dir)).expect("a skill directory");
        std::fs::write(skills.join(dir).join("SKILL.md"), text).expect("a skill");
    }
    let (session, pid) = terminal(root);
    let daemon = guested(root, pid);

    let listed = |menu: &serde_json::Value| -> Vec<(String, String)> {
        menu["commands"]
            .as_array()
            .expect("the commands")
            .iter()
            .map(|command| {
                let field = |name: &str| command[name].as_str().expect(name).to_owned();
                (field("command"), field("description"))
            })
            .collect()
    };
    let menus = chat.menus();
    let skills = [
        ("fewer_prompts", "Skill: Allow the read-only commands."),
        ("sync", "Skill: Bring the issues up to date."),
        ("code_review", "Skill: Review the current diff for bugs"),
    ]
    .map(|(command, description)| (command.to_owned(), description.to_owned()));
    for menu in &menus[..2] {
        assert!(listed(menu).ends_with(&skills));
    }
    assert!(
        listed(&menus[2])
            .iter()
            .all(|command| !skills.contains(command))
    );

    let typed = || std::fs::read_to_string(root.join("typed")).unwrap_or_default();
    chat.replies(
        GROUP,
        OWNER,
        "/fewer_prompts@klaudo_bot now",
        &from_session("01234567"),
    );
    wait_for(|| !typed().is_empty(), "the skill was never typed");
    assert_eq!(typed(), "`/fewer-prompts` now");
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A session of the skill `sync`, which `compact_after` lists, that reports each of
/// `later` once `go` lets it, and the message `command` that went to it.
fn compacting(
    command: &str,
    later: &[serde_json::Value],
) -> (TempDir, Receiver<Call>, Chat, Child, Daemon) {
    let (temporary, calls, chat) = prepare("compact-after");
    let root = temporary.path();
    let skill = root.join("home/.claude/skills/sync");
    std::fs::create_dir_all(&skill).expect("a skill directory");
    std::fs::write(skill.join("SKILL.md"), "---\nname: sync\n---\n").expect("a skill");
    configure(root, &json!({"compact_after": ["sync"]}));
    let later: Vec<_> = later
        .iter()
        .map(|later| {
            let mut event = later.clone();
            event["session_id"] = json!("0123456789abcdef");
            event["cwd"] = json!(project(root));
            if event["prompt_id"].is_null() {
                event["prompt_id"] = json!("p1");
            }
            event
        })
        .collect();
    let (session, pid) = reporting_terminal(root, &later);
    let daemon = guested(root, pid);
    chat.replies(GROUP, OWNER, command, &from_session("01234567"));
    wait_for(|| root.join("typed").exists(), "the skill was never typed");
    (temporary, calls, chat, session, daemon)
}

/// Lets the session of `compacting` report the events at `events`.
fn go(root: &Path, events: Range<usize>) {
    for index in events {
        std::fs::write(root.join(format!("go-{index}")), "").expect("a go");
    }
}

fn typed(root: &Path) -> String {
    std::fs::read_to_string(root.join("typed")).expect("typed")
}

fn ending(end: &str) -> serde_json::Value {
    json!({"hook_event_name": end, "last_assistant_message": "synced"})
}

fn submitted() -> serde_json::Value {
    json!({"hook_event_name": "UserPromptSubmit", "prompt": "`/sync`"})
}

/// A skill that `compact_after` lists compacts nothing through its own command, nor
/// through its compacting command when its turn fails.
#[test]
fn a_skill_alone_or_a_failed_turn_compacts_nothing() {
    for (command, end) in [
        ("/sync@klaudo_bot", "Stop"),
        ("/sync_compact@klaudo_bot", "StopFailure"),
    ] {
        let (temporary, calls, _chat, mut session, daemon) =
            compacting(command, &[submitted(), ending(end)]);
        go(temporary.path(), 0..2);
        collect(&calls, |call| call.markdown.ends_with("synced"));
        std::thread::sleep(GRACE);
        assert_eq!(
            typed(temporary.path()),
            "`/sync`",
            "{command} ending in {end}"
        );
        drop(daemon);
        let _ = session.kill();
        let _ = session.wait();
    }
}

/// A skill listed in `compact_after` is listed a second time, as a command that types
/// `/compact` once the skill's turn ends with an answer and no turn runs or waits, so a
/// prompt submitted while the skill runs goes first. The compaction answers the message
/// that asked for it.
#[test]
fn a_compacting_command_types_compact_once_the_skill_answers() {
    let later = [
        submitted(),
        json!({"hook_event_name": "UserPromptSubmit", "prompt": "more"}),
        ending("Stop"),
        json!({"hook_event_name": "Stop", "prompt_id": "p2", "last_assistant_message": "more done"}),
        json!({"hook_event_name": "PreCompact", "trigger": "manual"}),
        json!({"hook_event_name": "PostCompact", "trigger": "manual", "compact_summary": "<summary>all</summary>"}),
    ];
    let (temporary, calls, chat, mut session, daemon) =
        compacting("/sync_compact@klaudo_bot", &later);
    let root = temporary.path();
    let listed = chat.menus()[0]["commands"].to_string();
    assert!(
        listed.contains(
            r#"{"command":"sync","description":"Skill: sync"},{"command":"sync_compact","description":"Run /sync, then /compact"}"#
        ),
        "{listed}"
    );
    go(root, 0..3);
    collect(&calls, |call| call.markdown.ends_with("synced"));
    std::thread::sleep(GRACE);
    assert_eq!(
        typed(root),
        "`/sync`",
        "/compact was typed while a prompt waited"
    );
    go(root, 3..4);
    wait_for(
        || typed(root).ends_with("/compact"),
        "/compact was never typed",
    );
    assert_eq!(typed(root), "`/sync`/compact");
    go(root, 4..6);
    let made = collect(&calls, |call| {
        call.label == "sendRichMessage ring" && call.markdown.contains("#compact")
    });
    let [.., notice, answer, deleted] = &made[..] else {
        panic!("the compaction made {} calls", made.len());
    };
    assert_eq!(
        [&notice.label, &answer.label, &deleted.label],
        [
            "sendRichMessage silent",
            "sendRichMessage ring",
            "deleteMessage"
        ]
    );
    assert!(
        notice
            .markdown
            .ends_with("\n\nCompacting the conversation…")
    );
    assert_eq!(notice.reply["message_id"], 9000);
    assert_eq!(answer.reply["message_id"], 9000);
    assert_eq!(deleted.target, Some(notice.id));
    drop(daemon);
    let _ = session.kill();
    let _ = session.wait();
}

/// A prompt submitted while the skill runs may go into the skill's turn, or open one
/// turn together with another, which only the transcript records, and then waits for no
/// turn of its own ahead of the compaction.
#[test]
fn a_prompt_claude_code_took_in_holds_no_compaction_back() {
    let prompt = |text: &str| json!({"hook_event_name": "UserPromptSubmit", "prompt": text});
    let absorbed = json!({"type": "queue-operation", "operation": "remove",
        "reason": "absorbed_mid_turn", "content": "more"});
    let opened = |text: &str| json!({"type": "user", "message": {"content": text}});
    let together = json!({"hook_event_name": "Stop", "prompt_id": "p2",
        "last_assistant_message": "both done"});
    let cases = [
        (
            vec![submitted(), prompt("more"), ending("Stop")],
            vec![absorbed],
        ),
        (
            vec![
                submitted(),
                prompt("a"),
                prompt("b"),
                ending("Stop"),
                together,
            ],
            vec![opened("a"), opened("b")],
        ),
    ];
    for (later, transcribed) in cases {
        let (temporary, _calls, _chat, mut session, daemon) =
            compacting("/sync_compact@klaudo_bot", &later);
        let root = temporary.path();
        go(root, 0..1);
        std::thread::sleep(GRACE);
        let lines = transcribed
            .iter()
            .map(|entry| format!("{entry}\n"))
            .collect::<Vec<_>>()
            .concat();
        std::fs::write(root.join("0123456789abcdef.jsonl"), lines).expect("a transcript");
        go(root, 1..later.len());
        wait_for(
            || typed(root).ends_with("/compact"),
            "/compact was never typed",
        );
        drop(daemon);
        let _ = session.kill();
        let _ = session.wait();
    }
}

/// A name in `compact_after` that no skill of the menu has stops the daemon at start,
/// before it binds the socket a hook would leave its event at.
#[test]
fn a_daemon_stops_when_compact_after_names_no_skill() {
    let (temporary, _calls, _chat) = prepare("compact-after-unknown");
    let root = temporary.path();
    configure(root, &json!({"compact_after": ["gone"]}));
    let daemon = std::cell::RefCell::new(
        klaudo(root)
            .arg("listen")
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("run the daemon"),
    );
    let exited = || daemon.borrow_mut().try_wait().expect("the daemon's state");
    wait_for(|| exited().is_some(), "the daemon never stopped");
    assert!(!exited().expect("the daemon's exit").success());
    let mut log = String::new();
    let stderr = daemon.borrow_mut().stderr.take().expect("the log");
    std::io::Read::read_to_string(&mut { stderr }, &mut log).expect("the log");
    assert!(log.contains("compact_after: gone"), "{log}");
    assert!(!root.join("run/klaudo/listen.sock").exists());
}
