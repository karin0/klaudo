use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;

use serde_json::json;
use tempfile::TempDir;

use crate::common::{
    Call, Chat, Daemon, GROUP, GUEST, OWNER, STRANGER, collect, daemon, from_session, guested,
    hook, hook_in_pane, listening, now, prepare, project, replying_to, terminal, wait_for,
};

/// `/diff` answers under the head of the session a message would reach with a link to
/// the changes its working tree has not pushed, or those of the working tree holding the
/// directory it names, which the page then shows.
#[test]
fn diff_links_the_unpushed_changes_of_a_directory() {
    let (temporary, calls, chat) = reviewing("diff");
    let root = temporary.path();
    let project = project(root);
    let other = root.join("other");
    std::fs::create_dir(&other).expect("another repository");
    let git = |dir: &Path, args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&project, &["init", "-q"]);
    git(&project, &["add", "src/a.rs"]);
    git(&project, &["commit", "-qm", "first"]);
    let first = git(&project, &["rev-parse", "HEAD"]);
    git(&project, &["branch", "-q", "pushed"]);
    git(&project, &["branch", "-q", "--set-upstream-to=pushed"]);
    std::fs::write(project.join("src/a.rs"), "fn a() {}\nfn c() {}\n").expect("an edit");
    git(&project, &["commit", "-qam", "second"]);
    git(&other, &["init", "-q"]);
    git(&other, &["commit", "-q", "--allow-empty", "-m", "first"]);
    let head = git(&other, &["rev-parse", "HEAD"]);
    std::fs::write(other.join("n"), "new\n").expect("a new file");
    // An untracked file counts for nothing, so the link takes in only an added one.
    std::fs::write(other.join("u"), "untracked\n").expect("an untracked file");
    git(&other, &["add", "n"]);
    let (session, pid) = terminal(root);
    let (daemon, port) = served(root, pid);
    let said = |text: &str| {
        chat.replies(GROUP, OWNER, text, &from_session("01234567"));
        let made = collect(&calls, |call| call.label == "sendRichMessage silent");
        let said = made.last().expect("the answer");
        assert_eq!(said.reply["message_id"], 9000);
        said.markdown.clone()
    };
    let shown = |dir: &Path| {
        let dir = dir.canonicalize().expect("a directory");
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        dir.strip_prefix(&home).map_or_else(
            |_| dir.display().to_string(),
            |rest| format!("~/{}", rest.display()),
        )
    };

    let start = format!("{SHARED}_{first}_Lg");
    assert_eq!(
        said("/diff"),
        format!(
            "**project** `01234567`\n\n\
             [Review changes: 1 commit, 1 file, +1 -1](https://t.me/klaudo_bot?startapp={start}) in `{}`",
            shown(&project)
        )
    );

    let other_top = other.canonicalize().expect("a directory");
    let start = format!(
        "{SHARED}_{head}_{}",
        base64url(&other_top.display().to_string())
    );
    assert_eq!(
        said(&format!("/diff {}", other.display())),
        format!(
            "**project** `01234567`\n\n\
             [Review changes: 1 file, +1 -0](https://t.me/klaudo_bot?startapp={start}) in `{}`",
            shown(&other)
        )
    );
    let (status, opened) = page(port, "GET", "/api/open", &signed(OWNER, &start), "");
    assert_eq!(status, 200, "{opened}");
    let opened: serde_json::Value = serde_json::from_str(&opened).expect("changes");
    let patch = opened["patch"].as_str().expect("a patch");
    assert!(
        patch.contains("+++ b/u\n@@ -0,0 +1,1 @@\n+untracked\n"),
        "{patch}"
    );

    git(&project, &["push", "-q", ".", "HEAD:pushed"]);
    assert_eq!(
        said("/diff"),
        format!(
            "**project** `01234567`\n\n`{}` has no unpushed changes",
            shown(&project)
        )
    );

    chat.replies(GROUP, OWNER, "/diff /nowhere", &from_session("01234567"));
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert_eq!(
        made.last().expect("the answer").markdown,
        "`/nowhere` is not a directory"
    );

    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A daemon serving no review page has no link for `/diff` to post.
#[test]
fn diff_needs_the_review_page() {
    let (temporary, calls, chat) = prepare("diff-unserved");
    let root = temporary.path();
    let daemon = daemon(root);
    chat.says(OWNER, OWNER, "/diff");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert_eq!(
        made.last().expect("the answer").markdown,
        "no session has run here to show the changes of"
    );
    hook(
        root,
        &json!({"hook_event_name": "SessionStart", "session_id": "aaaaaaaa", "cwd": root}),
    );
    chat.says(OWNER, OWNER, "/diff");
    let made = collect(&calls, |call| call.label.starts_with("sendRichMessage"));
    assert_eq!(
        made.last().expect("the answer").markdown,
        "this daemon serves no review page; set `WEB_LISTEN`"
    );
    drop(daemon);
}

/// The Mini App a file link in an answer opens shows the file to whoever Telegram vouches
/// for, within what a reply of theirs could reach.
#[test]
fn the_mini_app_shows_a_file_to_whom_a_reply_could_reach() {
    let (temporary, _calls, _chat) = reviewing("review-file");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let (daemon, port) = served(root, pid);
    let page = |path: &str, data: &str| page(port, "GET", path, data, "");

    let (status, index) = page("/", "");
    assert_eq!(status, 200);
    let script = index
        .split("src=\".")
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .expect("the page loads its script");
    assert_eq!(page(script, "").0, 200, "{script}");

    let (status, shown) = page("/api/open", &signed(OWNER, &link(SHARED, "src/a.rs")));
    assert_eq!(status, 200, "{shown}");
    let lines = json!({"from": 2, "to": 2});
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&shown).expect("files"),
        json!({"context": 5, "kind": "files", "start": null, "files": [{"path": "src/a.rs",
            "lines": [lines], "content": "fn a() {}\nfn b() {}\n"}], "file": 0, "lines": lines})
    );
    // The owner can read anything a shell of theirs could, and a guest neither a session
    // outside `CHAT_PROJECTS` nor a file outside them.
    let both = format!("{SHARED}_1_0__{}", base64url("src/a.rs#L2\n../outside"));
    let read = |user: i64| {
        let (status, shown) = page("/api/open", &signed(user, &both));
        assert_eq!(status, 200, "{shown}");
        let shown: serde_json::Value = serde_json::from_str(&shown).expect("files");
        (
            shown["files"][0]["content"].is_string(),
            shown["files"][1].clone(),
        )
    };
    let (_, outside) = read(OWNER);
    assert!(outside["content"].is_string(), "{outside}");
    let (inside, outside) = read(GUEST);
    assert!(inside);
    assert_eq!(
        outside["refusal"],
        json!("that project is not open to guests")
    );
    let elsewhere = link("fedcba9876543210", "project/src/a.rs");
    let (status, refusal) = page("/api/open", &signed(GUEST, &elsewhere));
    assert_eq!(
        (status, refusal.as_str()),
        (409, "that project is not open to guests")
    );
    let (status, _) = page("/api/open", &signed(GUEST, &link(SHARED, "src/a.rs")));
    assert_eq!(status, 200);
    let stranger = signed(STRANGER, &link(SHARED, "src/a.rs"));
    assert_eq!(page("/api/open", &stranger).0, 403);
    let owner = signed(OWNER, &link(SHARED, "src/a.rs"));
    let forged = owner.replace("first_name%22%3A%22Ann", "first_name%22%3A%22Bob");
    assert_ne!(forged, owner);
    assert_eq!(page("/api/open", &forged).0, 401);
    assert_eq!(page("/api/open", "").0, 401);

    // In a working tree, the files show their changes since the link's commit to whoever
    // may see the whole tree, with paths from its top, and only the files to anyone else.
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    git(&["init", "-q"]);
    git(&["add", "project/src/a.rs"]);
    git(&["commit", "-qm", "first"]);
    let head = git(&["rev-parse", "HEAD"]);
    let since = format!("{SHARED}_0_1_{head}_{}", base64url("src/a.rs#L2"));
    let opened = |user: i64| {
        let (status, shown) = page("/api/open", &signed(user, &since));
        assert_eq!(status, 200, "{shown}");
        let shown: serde_json::Value = serde_json::from_str(&shown).expect("files");
        (
            shown["start"]["since"].clone(),
            shown["files"][0]["path"].clone(),
        )
    };
    assert_eq!(opened(OWNER), (json!(head), json!("project/src/a.rs")));
    assert_eq!(opened(GUEST), (json!(null), json!("src/a.rs")));
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A review sent from the Mini App is typed into its session behind a quote of it in the
/// chat, which the turn it starts replies to, and the answer's file links open the page.
#[test]
fn a_review_from_the_mini_app_is_typed_into_its_session() {
    let (temporary, calls, _chat) = reviewing("review");
    let root = temporary.path();
    let (session, pid) = terminal(root);
    let (daemon, port) = served(root, pid);

    let owner = signed(OWNER, &link(SHARED, "src/a.rs"));
    let review = json!({"notes": [{"new": {"commit": null, "path": "src/a.rs", "from": 2, "to": 2},
        "old": null, "lines": [" fn b() {}"], "text": "rename it", "suggestion": null}], "text": ""});
    let (status, refusal) = page(port, "POST", "/api/review", &owner, &review.to_string());
    assert_eq!(status, 204, "{refusal}");
    let prompt = "Review:\n\nsrc/a.rs:2\n> fn b() {}\nrename it";
    let typed = root.join("typed");
    wait_for(
        || std::fs::read_to_string(&typed).is_ok_and(|typed| typed == prompt),
        "the review was never typed",
    );
    let made = collect(&calls, |call| call.label == "sendRichMessage silent");
    let quoted = made.last().expect("the review in the chat");
    assert_eq!(quoted.chat, Some(GROUP));
    // The place of the comment opens its lines on the page.
    assert_eq!(
        quoted.markdown,
        format!(
            "**project** `01234567`\n\n>Review:  \n>  \n\
             >[src/a\\.rs:2](https://t.me/klaudo_bot?startapp={})  \n\
             >\\> fn b\\(\\) \\{{\\}}  \n>rename it",
            link(SHARED, "src/a.rs")
        )
    );

    for event in [
        json!({"hook_event_name": "UserPromptSubmit", "prompt": prompt}),
        json!({"hook_event_name": "Stop", "last_assistant_message": "Renamed [b](src/a.rs#L2)."}),
    ] {
        let mut event = event;
        event["session_id"] = json!(SHARED);
        event["cwd"] = json!(project(root));
        event["prompt_id"] = json!("aaaaaaaa-1111");
        hook_in_pane(root, &event);
    }
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let reaction = made
        .iter()
        .find(|call| call.label == "setMessageReaction")
        .expect("the review marked as read");
    assert_eq!(reaction.target, Some(quoted.id));
    let answer = made.last().expect("the answer");
    assert_eq!(answer.reply, replying_to(quoted.id));
    let opening = format!(
        "Renamed [b](https://t.me/klaudo_bot?startapp={}).",
        link(SHARED, "src/a.rs")
    );
    assert!(answer.markdown.ends_with(&opening), "{}", answer.markdown);

    // The hooks reported from a process the pane does not hold, so the pane no longer
    // holds the session, and a review now is refused and its quote taken back.
    let (status, refusal) = page(port, "POST", "/api/review", &owner, &review.to_string());
    assert_eq!(status, 409);
    assert!(
        refusal.starts_with("that terminal no longer holds the session"),
        "{refusal}"
    );
    let made = collect(&calls, |call| call.label == "deleteMessage");
    let posted = made
        .iter()
        .find(|call| call.label == "sendRichMessage silent")
        .expect("the refused review in the chat");
    assert_eq!(made.last().and_then(|call| call.target), Some(posted.id));
    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A turn that changed its working tree ends with a link to the changes, which the Mini
/// App shows since the turn's start, and whose removed lines a review names as of it.
#[test]
fn a_turn_that_changed_its_working_tree_links_to_its_changes() {
    let (temporary, calls, _chat) = reviewing("review-changes");
    let root = temporary.path();
    let project = project(root);
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .arg("-C")
            .arg(&project)
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    std::fs::write(project.join("src/u.rs"), "fn u() {}\n").expect("a file");
    git(&["init", "-q"]);
    git(&["add", "src"]);
    git(&["commit", "-qm", "first"]);
    let head = git(&["rev-parse", "HEAD"]);
    let (session, pid) = terminal(root);
    let (daemon, port) = served(root, pid);

    std::fs::write(project.join("src/a.rs"), "fn a() {}\nfn c() {}\n").expect("an edit");
    std::fs::write(project.join("src/n.rs"), "fn n() {}\n").expect("a new file");
    // The review goes first, since the hooks below report from a process the pane does
    // not hold.
    let start = format!("{SHARED}_{head}_Lg");
    let owner = signed(OWNER, &start);
    let (status, opened) = page(port, "GET", "/api/open", &owner, "");
    assert_eq!(status, 200, "{opened}");
    let opened: serde_json::Value = serde_json::from_str(&opened).expect("changes");
    assert_eq!(opened["kind"], json!("changes"));
    assert_eq!(opened["start"]["since"], json!(head));
    let patch = opened["patch"].as_str().expect("a patch");
    assert!(patch.contains("-fn b() {}\n+fn c() {}\n"), "{patch}");
    assert!(
        patch.contains("+++ b/src/n.rs\n@@ -0,0 +1,1 @@\n+fn n() {}\n"),
        "{patch}"
    );
    let moved = page(port, "GET", "/api/open?since=HEAD", &owner, "");
    assert_eq!(moved, (422, "HEAD is no commit hash".to_owned()));

    // A page of files shows each one's changes: an edited file with its old text, a new
    // one with an empty old text, and an unchanged one with none.
    let files = format!(
        "{SHARED}_0_0_{head}_{}",
        base64url("src/a.rs\nsrc/n.rs\nsrc/u.rs")
    );
    let (status, opened) = page(port, "GET", "/api/open", &signed(OWNER, &files), "");
    assert_eq!(status, 200, "{opened}");
    let opened: serde_json::Value = serde_json::from_str(&opened).expect("files");
    assert_eq!(opened["start"]["since"], json!(head));
    assert_eq!(
        opened["files"],
        json!([
            {"path": "src/a.rs", "lines": [], "content": "fn a() {}\nfn c() {}\n",
                "old": "fn a() {}\nfn b() {}\n"},
            {"path": "src/n.rs", "lines": [], "content": "fn n() {}\n", "old": ""},
            {"path": "src/u.rs", "lines": [], "content": "fn u() {}\n"},
        ])
    );

    uncommitted(port, &head, &[&owner, &signed(OWNER, &files)]);

    let review = json!({"notes": [{
        "new": {"commit": null, "path": "src/a.rs", "from": 2, "to": 2},
        "old": {"commit": head, "path": "src/a.rs", "from": 2, "to": 2},
        "lines": ["-fn b() {}", "+fn c() {}"], "text": "why c?", "suggestion": null}], "text": ""});
    let (status, refusal) = page(port, "POST", "/api/review", &owner, &review.to_string());
    assert_eq!(status, 204, "{refusal}");
    let short = &head[..12];
    let prompt = format!(
        "Review:\n\nsrc/a.rs:2 (was {short}:src/a.rs:2)\n```diff\n-fn b() {{}}\n+fn c() {{}}\n```\nwhy c?"
    );
    let typed = root.join("typed");
    wait_for(
        || std::fs::read_to_string(&typed).is_ok_and(|typed| typed == prompt),
        "the review was never typed",
    );
    // The quote links to the lines of the file as it is, with the changes since the
    // commit the reviewed page started from, and has the lines of that commit in a code
    // span.
    let file = format!("{SHARED}_0_1_{head}_{}", base64url("src/a.rs#L2"));
    let made = collect(&calls, |call| call.label == "sendRichMessage silent");
    let quoted = made.last().expect("the review in the chat");
    let place = format!(
        ">[src/a\\.rs:2](https://t.me/klaudo_bot?startapp={file}) \\(was `{short}:src/a.rs:2`\\)  \n"
    );
    assert!(quoted.markdown.contains(&place), "{}", quoted.markdown);
    let event = |event: serde_json::Value| {
        let mut event = event;
        event["session_id"] = json!(SHARED);
        event["cwd"] = json!(project);
        event["prompt_id"] = json!("aaaaaaaa-1111");
        hook_in_pane(root, &event);
    };
    event(json!({"hook_event_name": "UserPromptSubmit", "prompt": "rename b"}));
    event(
        json!({"hook_event_name": "Stop", "last_assistant_message": "Renamed [c](src/a.rs#L2)."}),
    );
    let made = collect(&calls, |call| call.label == "sendRichMessage ring");
    let answer = made.last().expect("the answer");
    let linked =
        format!("[Review changes: 1 file, +1 -1](https://t.me/klaudo_bot?startapp={start})");
    assert!(answer.markdown.contains(&linked), "{}", answer.markdown);
    // A file link of the turn shows the file's changes since the turn started.
    let renamed = format!("[c](https://t.me/klaudo_bot?startapp={file})");
    assert!(answer.markdown.contains(&renamed), "{}", answer.markdown);

    drop(daemon);
    let mut session = session;
    let _ = session.kill();
    let _ = session.wait();
}

/// A bot without a main Mini App has no link for the files an answer names, so a daemon
/// set to serve the page stops.
#[test]
fn a_daemon_serving_the_page_stops_when_the_bot_has_no_main_mini_app() {
    let (temporary, _calls, chat) = reviewing("no-mini-app");
    chat.main_app.store(false, Ordering::Relaxed);
    let root = temporary.path();
    let mut daemon = daemon(root);
    wait_for(
        || {
            std::fs::read_to_string(root.join("log.txt"))
                .is_ok_and(|log| log.contains("the bot has no main Mini App"))
        },
        "the daemon never told why it stopped",
    );
    assert!(!daemon.child.wait().expect("the daemon's exit").success());
}

/// The session in `CHAT_PROJECTS` that `guested` seeds.
const SHARED: &str = "0123456789abcdef";

/// A test whose env file has the daemon serve the bot's main Mini App on a port the
/// kernel picks, with a file `src/a.rs` in the project and one outside it.
fn reviewing(name: &str) -> (TempDir, Receiver<Call>, Chat) {
    let (temporary, calls, chat) = prepare(name);
    chat.main_app.store(true, Ordering::Relaxed);
    let root = temporary.path();
    let mut env = std::fs::OpenOptions::new()
        .append(true)
        .open(root.join("config/klaudo/env"))
        .expect("credentials");
    writeln!(
        env,
        "WEB_LISTEN=127.0.0.1:0\nINIT_DATA_KEY={}",
        telegram_public_key()
    )
    .expect("the page's settings");
    std::fs::create_dir(project(root).join("src")).expect("a source directory");
    std::fs::write(project(root).join("src/a.rs"), "fn a() {}\nfn b() {}\n").expect("a file");
    std::fs::write(root.join("outside"), "kept from guests\n").expect("a file outside");
    (temporary, calls, chat)
}

/// The daemon of `guested`, once it serves the page, and the port it serves it on.
fn served(root: &Path, pid: u32) -> (Daemon, u16) {
    let daemon = guested(root, pid);
    wait_for(
        || listening(&daemon).is_some(),
        "the daemon never served the page",
    );
    let port = listening(&daemon).expect("the page's port");
    (daemon, port)
}

/// The `startapp` parameter of a message's one link, to line 2 of `path` in `session`,
/// which runs in no working tree.
fn link(session: &str, path: &str) -> String {
    format!("{session}_0_1__{}", base64url(&format!("{path}#L2")))
}

/// `text` in base64url, as a link carries a path.
fn base64url(text: &str) -> String {
    use base64::Engine;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(text)
}

/// The key Telegram would sign `initData` with, were its private half the tests'.
fn telegram_key() -> ring::signature::Ed25519KeyPair {
    ring::signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).expect("a key from any seed")
}

/// The public half of `telegram_key`, in hex.
fn telegram_public_key() -> String {
    use ring::signature::KeyPair;
    telegram_key()
        .public_key()
        .as_ref()
        .iter()
        .fold(String::new(), |key, byte| format!("{key}{byte:02x}"))
}

/// Asserts what the page of each of `links` is answered about the commits since `head`,
/// the commit checked out, and about `src/a.rs`, which the working tree has edited.
fn uncommitted(port: u16, head: &str, links: &[&str]) {
    // No commit since the start has a change to show, of the lines linked or of any.
    let steps = format!("/api/steps?since={head}");
    for link in links {
        let (status, steps) = page(port, "GET", &steps, link, "");
        assert_eq!(status, 200, "{steps}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&steps).expect("steps"),
            json!({"steps": [], "more": false})
        );
    }
    // A change is expanded with the file as it is, and a commit's change with the file
    // as of the commit.
    for (at, new) in [("", "fn c() {}"), (&*format!("&at={head}"), "fn b() {}")] {
        let contents = format!("/api/contents?since={head}{at}&path=src/a.rs&prev=src/a.rs");
        let (status, contents) = page(port, "GET", &contents, links[0], "");
        assert_eq!(status, 200, "{contents}");
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&contents).expect("contents"),
            json!({"old": "fn a() {}\nfn b() {}\n", "new": format!("fn a() {{}}\n{new}\n")})
        );
    }
}

/// The `initData` Telegram hands the Mini App of the test's bot when `user` opens it from
/// a link carrying `start`.
fn signed(user: i64, start: &str) -> String {
    use base64::Engine;
    let fields = [
        ("auth_date", now().to_string()),
        ("query_id", "AAE".to_owned()),
        ("start_param", start.to_owned()),
        ("user", json!({"id": user, "first_name": "Ann"}).to_string()),
    ];
    let checked = std::iter::once("111111:WebAppData".to_owned())
        .chain(fields.iter().map(|(name, value)| format!("{name}={value}")))
        .collect::<Vec<_>>()
        .join("\n");
    let signature = telegram_key().sign(checked.as_bytes());
    form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .append_pair(
            "signature",
            &base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(signature),
        )
        .finish()
}

/// What the page's server answers a request, as its status and its body.
fn page(port: u16, method: &str, path: &str, data: &str, body: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("the page's server");
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: tma {data}\r\n\
         Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
    .expect("a request");
    let mut answer = String::new();
    stream.read_to_string(&mut answer).expect("an answer");
    let (head, body) = answer.split_once("\r\n\r\n").expect("a head and a body");
    let status = head
        .split(' ')
        .nth(1)
        .and_then(|status| status.parse().ok())
        .expect("a status");
    (status, body.to_owned())
}
