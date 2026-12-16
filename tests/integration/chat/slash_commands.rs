use serde_json::json;

use crate::common::{
    GROUP, GUEST, OWNER, daemon, from_session, guested, prepare, terminal, wait_for,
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
