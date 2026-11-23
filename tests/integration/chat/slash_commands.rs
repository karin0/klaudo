use serde_json::json;

use crate::common::{GROUP, GUEST, OWNER, daemon, prepare};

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
    // With no `ATTACH_COMMAND`, there is nothing for `/attach` to run.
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
