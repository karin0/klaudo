//! The settings of a machine: its bot's token in `env`, which holds nothing else, and
//! every other setting in `config.toml`, both under `$XDG_CONFIG_HOME/klaudo`. Every
//! `klaudo` process reads them for itself, so a hook command is the binary's own path.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use serde::Deserialize;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// The one person answered, whose private chat with the bot has the same id.
    pub user: i64,
    #[serde(default)]
    pub chats: Vec<Group>,
    #[serde(default)]
    pub guest_push: bool,
    pub idle_hours: Option<u64>,
    pub attach_command: Option<PathBuf>,
    pub issues_command: Option<PathBuf>,
    pub web_listen: Option<SocketAddr>,
    /// The skills of the command menu listed a second time, as a command that types
    /// `/compact` once the skill's turn ends with an answer.
    #[serde(default)]
    pub compact_after: Vec<String>,
    /// Where the Bot API is reached, such as a local Bot API server, or the tests'
    /// stand-in.
    #[serde(default = "api_base")]
    pub api_base: String,
    /// The public key Telegram signs what it hands a Mini App with, which the tests
    /// replace with their own.
    pub init_data_key: Option<String>,
    #[serde(skip)]
    pub token: String,
}

/// A group turns go to: the directories whose sessions post there, and the guests
/// answered there.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Group {
    pub id: i64,
    pub projects: Vec<PathBuf>,
    #[serde(default)]
    pub guests: Vec<i64>,
}

fn api_base() -> String {
    "https://api.telegram.org".to_owned()
}

/// The settings, read on first use.
pub fn config() -> &'static Config {
    static CONFIG: OnceLock<Config> = OnceLock::new();
    CONFIG.get_or_init(|| {
        let dir = crate::xdg_home("XDG_CONFIG_HOME", ".config").join("klaudo");
        let path = dir.join("config.toml");
        let text = std::fs::read_to_string(&path)
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        let mut config = parse(&text).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        config.token = token(&dir.join("env"));
        config
    })
}

fn parse(text: &str) -> Result<Config, String> {
    let config: Config = toml::from_str(text).map_err(|error| error.to_string())?;
    if config.user <= 0 {
        return Err(format!("user {} is not a person", config.user));
    }
    for (index, group) in config.chats.iter().enumerate() {
        let id = group.id;
        if id >= 0 {
            return Err(format!("chat {id} is not a group"));
        }
        if config.chats[..index].iter().any(|other| other.id == id) {
            return Err(format!("chat {id} is listed twice"));
        }
        if let Some(project) = group.projects.iter().find(|project| !project.is_absolute()) {
            return Err(format!(
                "chat {id} lists {}, which is not an absolute directory",
                project.display()
            ));
        }
        let mut earlier = config.chats[..index]
            .iter()
            .flat_map(|other| &other.projects);
        if let Some(project) = earlier.find(|project| group.projects.contains(project)) {
            return Err(format!(
                "chat {id} lists {}, which another chat lists",
                project.display()
            ));
        }
    }
    Ok(config)
}

/// `BOT_TOKEN`, the one setting of the file at `path`. A line that assigns nothing
/// stays out of the message, since it may hold the token.
fn token(path: &Path) -> String {
    let entries =
        dotenvy::from_path_iter(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    let mut assigned: HashMap<String, String> = entries
        .map(|entry| {
            entry.unwrap_or_else(|_| panic!("{} holds a line that assigns nothing", path.display()))
        })
        .collect();
    let token = assigned
        .remove("BOT_TOKEN")
        .unwrap_or_else(|| panic!("BOT_TOKEN is not in {}", path.display()));
    if let Some(name) = assigned.keys().next() {
        panic!(
            "{} holds {name}, which belongs in config.toml beside it",
            path.display()
        );
    }
    token
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_holds_its_groups() {
        let config = parse(
            "user = 7\n[[chats]]\nid = -1001\nprojects = ['/home/u/work']\nguests = [9]\n\
             [[chats]]\nid = -1002\nprojects = ['/srv/bot']\n",
        )
        .expect("a valid config");
        assert_eq!(config.user, 7);
        assert_eq!(
            config
                .chats
                .iter()
                .map(|group| (group.id, group.guests.as_slice()))
                .collect::<Vec<_>>(),
            [(-1001, &[9][..]), (-1002, &[][..])]
        );
        assert_eq!(config.api_base, "https://api.telegram.org");
        assert!(!config.guest_push);
    }

    #[test]
    fn the_example_in_the_readme_is_a_config() {
        let readme = include_str!("../README.md");
        let (_, example) = readme.split_once("```toml\n").expect("an example");
        let (example, _) = example.split_once("```").expect("the end of the example");
        let config = parse(example).expect("a valid config");
        assert_eq!(config.chats.len(), 2);
    }

    #[test]
    fn a_config_out_of_shape_is_refused() {
        let refused = |text: &str| parse(text).err().unwrap_or_default();
        let chat =
            |id: &str, project: &str| format!("[[chats]]\nid = {id}\nprojects = ['{project}']\n");
        assert!(refused("").contains("missing field `user`"));
        assert!(refused("user = 7\nchat_id = 7\n").contains("unknown field `chat_id`"));
        assert_eq!(
            refused(&format!("user = 7\n{}", chat("42", "/a"))),
            "chat 42 is not a group"
        );
        assert_eq!(
            refused(&format!(
                "user = 7\n{}{}",
                chat("-1", "/a"),
                chat("-1", "/b")
            )),
            "chat -1 is listed twice"
        );
        assert_eq!(
            refused(&format!("user = 7\n{}", chat("-1", "work"))),
            "chat -1 lists work, which is not an absolute directory"
        );
        assert_eq!(
            refused(&format!(
                "user = 7\n{}{}",
                chat("-1", "/a"),
                chat("-2", "/a/")
            )),
            "chat -2 lists /a, which another chat lists"
        );
        assert_eq!(
            refused(&format!("user = -1\n{}", chat("-2", "/a"))),
            "user -1 is not a person"
        );
    }

    #[test]
    fn the_token_file_a_shell_used_to_source_reads_as_it_stands() {
        let file = tempfile::NamedTempFile::new().expect("a file of the test's own");
        std::fs::write(file.path(), "# credentials\nexport BOT_TOKEN='123:abc'\n")
            .expect("the test writes its own file");
        assert_eq!(token(file.path()), "123:abc");
    }

    #[test]
    #[should_panic(expected = "holds USER_ID, which belongs in config.toml")]
    fn a_token_file_holding_another_setting_stops_the_process() {
        let file = tempfile::NamedTempFile::new().expect("a file of the test's own");
        std::fs::write(file.path(), "BOT_TOKEN=123:abc\nUSER_ID=7\n")
            .expect("the test writes its own file");
        token(file.path());
    }
}
