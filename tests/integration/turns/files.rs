use serde_json::json;

use crate::common::{GROUP, OWNER, collect, daemon, hook, klaudo, prepare, project, replying_to};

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
