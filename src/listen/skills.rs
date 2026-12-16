//! The skills the command menu offers. A message naming one reaches Claude as text, and
//! Claude invokes the skill through its Skill tool.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use serde::Deserialize;

/// The skills Claude Code bundles that the menu offers, each with the line it is listed
/// under. Claude Code keeps no file listing them.
const BUNDLED: &[(&str, &str)] = &[("code-review", "Review the current diff for bugs")];

/// The most characters Telegram lists a command under.
const DESCRIPTION_MAX: usize = 256;
/// The most characters a bot command holds.
const COMMAND_MAX: usize = 32;

/// What the line of each skill in the menu opens with, which tells it from the daemon's
/// commands.
const MARK: &str = "Skill: ";

/// A skill and a bot command the menu lists it as.
pub(super) struct Skill {
    pub(super) name: String,
    /// The name with each `-` as `_`, since a bot command takes only lowercase letters,
    /// digits and underscores.
    pub(super) command: String,
    pub(super) description: String,
    /// Whether the daemon types `/compact` once the skill's turn ends with an answer.
    pub(super) compacts: bool,
}

/// The frontmatter of a `SKILL.md`.
#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct Front {
    name: Option<String>,
    description: Option<String>,
    #[serde(default = "invocable")]
    user_invocable: bool,
    /// Keeps the skill from Claude's Skill tool, which is the way a message reaches it.
    #[serde(default)]
    disable_model_invocation: bool,
}

fn invocable() -> bool {
    true
}

/// The skills of the Claude Code config directory `config` that a message can invoke, in
/// the order of their names, followed by the bundled ones, each command listed once and
/// none of `taken`, so a skill of the directory shadows a bundled one. Each skill named in
/// `compacting` is listed a second time right after itself, as its command followed by
/// `_compact`, which compacts. A name there that none of them has, or a command it makes
/// that is too long or taken, is the error.
pub(super) fn read(
    config: &Path,
    taken: &[&str],
    compacting: &[String],
) -> Result<Vec<Skill>, String> {
    let mut skills: Vec<Skill> = match fs::read_dir(config.join("skills")) {
        Ok(entries) => entries
            .filter_map(|entry| skill(&entry.ok()?.path()))
            .collect(),
        Err(_) => Vec::new(),
    };
    skills.sort_by(|a, b| a.name.cmp(&b.name));
    skills.extend(
        BUNDLED
            .iter()
            .filter_map(|&(name, description)| listed(name.to_owned(), description)),
    );
    let mut seen: HashSet<String> = taken.iter().map(|&command| command.to_owned()).collect();
    skills.retain(|skill| {
        let fresh = seen.insert(skill.command.clone());
        if !fresh && !BUNDLED.iter().any(|&(name, _)| name == skill.name) {
            log::warn!(
                "skill {} repeats the command /{}",
                skill.name,
                skill.command
            );
        }
        fresh
    });
    for name in compacting {
        let at = skills
            .iter()
            .position(|skill| &skill.name == name)
            .ok_or_else(|| format!("{name} is no skill of the command menu"))?;
        let command = format!("{}_compact", skills[at].command);
        if command.len() > COMMAND_MAX {
            return Err(format!("/{command} is longer than a bot command"));
        }
        if !seen.insert(command.clone()) {
            return Err(format!("/{command} is already a command"));
        }
        skills.insert(
            at + 1,
            Skill {
                name: name.clone(),
                command,
                description: format!("Run /{name}, then /compact"),
                compacts: true,
            },
        );
    }
    Ok(skills)
}

/// The skill in `dir`, if its `SKILL.md` lets its user and Claude invoke it.
fn skill(dir: &Path) -> Option<Skill> {
    let text = fs::read_to_string(dir.join("SKILL.md")).ok()?;
    let front: Front = serde_saphyr::from_str(&frontmatter(&text))
        .inspect_err(|error| log::warn!("{}/SKILL.md: {error}", dir.display()))
        .ok()?;
    if !front.user_invocable || front.disable_model_invocation {
        return None;
    }
    let name = front
        .name
        .or_else(|| Some(dir.file_name()?.to_str()?.to_owned()))?;
    let description = front.description.unwrap_or_default();
    listed(name, sentence(&description))
}

/// `name` as the menu lists it under `description` after the mark of a skill, or under its
/// own name without one.
/// A skill whose name makes no bot command stays out of the menu.
fn listed(name: String, description: &str) -> Option<Skill> {
    let command = name.replace('-', "_");
    let valid = (1..=COMMAND_MAX).contains(&command.len())
        && command
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_');
    if !valid {
        log::warn!("skill {name} makes no bot command");
        return None;
    }
    let shown = if description.is_empty() {
        &name
    } else {
        description
    };
    let description = format!("{MARK}{shown}")
        .chars()
        .take(DESCRIPTION_MAX)
        .collect();
    Some(Skill {
        name,
        command,
        description,
        compacts: false,
    })
}

/// The frontmatter that `text` opens with between two lines of `---`, if any.
fn frontmatter(text: &str) -> String {
    let lines: Vec<&str> = text.trim_start_matches('\u{feff}').lines().collect();
    match lines.split_first() {
        Some((&"---", rest)) => rest
            .iter()
            .position(|&line| line == "---")
            .map(|end| rest[..end].join("\n")),
        _ => None,
    }
    .unwrap_or_default()
}

/// The first sentence of `text`, since a skill's description goes on to tell Claude when
/// to invoke it.
fn sentence(text: &str) -> &str {
    let text = text.trim();
    text.find(". ").map_or(text, |end| &text[..=end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skill_is_listed_under_the_first_sentence_of_its_description() {
        assert_eq!(
            sentence("Hand it over. Use it only when asked."),
            "Hand it over."
        );
        assert_eq!(sentence(" Hand it over "), "Hand it over");
        let skill = listed("fewer-prompts".to_owned(), "").expect("a valid name");
        assert_eq!(
            (skill.command.as_str(), skill.description.as_str()),
            ("fewer_prompts", "Skill: fewer-prompts")
        );
        assert!(listed("Upper".to_owned(), "x").is_none());
    }

    #[test]
    fn the_frontmatter_is_found_in_any_line_ending() {
        assert_eq!(
            frontmatter("\u{feff}---\r\nuser-invocable: false\r\n---\r\nbody"),
            "user-invocable: false"
        );
        assert_eq!(frontmatter("---\nname: a\n----\n---\n"), "name: a\n----");
        assert_eq!(frontmatter("---\nname: a\n"), "");
        assert_eq!(frontmatter("# title\n---\nname: a\n---\n"), "");
    }

    #[test]
    fn each_command_is_listed_once_and_only_for_a_skill_claude_can_invoke() {
        let config = tempfile::tempdir().expect("a directory");
        for (dir, front) in [
            ("one", "name: sync"),
            ("sync", "description: Another."),
            ("review", "name: code_review\ndescription: Mine."),
            ("deploy", "disable-model-invocation: true"),
            ("usage", "description: Taken."),
        ] {
            let dir = config.path().join("skills").join(dir);
            fs::create_dir_all(&dir).expect("a skill directory");
            fs::write(dir.join("SKILL.md"), format!("---\n{front}\n---\n")).expect("a skill");
        }
        let skills = read(config.path(), &["usage"], &[]).expect("no skill to compact after");
        let listed: Vec<_> = skills
            .iter()
            .map(|skill| (skill.command.as_str(), skill.description.as_str()))
            .collect();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0], ("code_review", "Skill: Mine."));
        assert_eq!(listed[1].0, "sync");
    }

    #[test]
    fn a_skill_named_to_compact_is_listed_again_as_its_compacting_command() {
        let config = tempfile::tempdir().expect("a directory");
        for name in ["sync", "sync-compact", "twenty-four-characters-x"] {
            let dir = config.path().join("skills").join(name);
            fs::create_dir_all(&dir).expect("a skill directory");
            fs::write(dir.join("SKILL.md"), "---\n---\n").expect("a skill");
        }
        let read = |names: &[&str]| {
            let names: Vec<_> = names.iter().map(|&name| name.to_owned()).collect();
            read(config.path(), &[], &names)
        };
        let skills = read(&["twenty-four-characters-x"]).expect("a command of 32 characters");
        let listed: Vec<_> = skills
            .iter()
            .map(|skill| {
                (
                    skill.name.as_str(),
                    skill.command.as_str(),
                    skill.description.as_str(),
                    skill.compacts,
                )
            })
            .collect();
        assert_eq!(
            listed[1..4],
            [
                ("sync-compact", "sync_compact", "Skill: sync-compact", false),
                (
                    "twenty-four-characters-x",
                    "twenty_four_characters_x",
                    "Skill: twenty-four-characters-x",
                    false
                ),
                (
                    "twenty-four-characters-x",
                    "twenty_four_characters_x_compact",
                    "Run /twenty-four-characters-x, then /compact",
                    true
                ),
            ]
        );
        assert_eq!(
            read(&["gone"]).err().as_deref(),
            Some("gone is no skill of the command menu")
        );
        assert_eq!(
            read(&["sync"]).err().as_deref(),
            Some("/sync_compact is already a command")
        );
        let dir = config.path().join("skills/twenty-four-characters-xyz");
        fs::create_dir_all(&dir).expect("a skill directory");
        fs::write(dir.join("SKILL.md"), "---\n---\n").expect("a skill");
        assert_eq!(
            read(&["twenty-four-characters-xyz"]).err().as_deref(),
            Some("/twenty_four_characters_xyz_compact is longer than a bot command")
        );
    }
}
