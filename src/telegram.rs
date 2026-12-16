use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use pulldown_cmark::{Event, LinkType, Options, Parser, Tag, TagEnd};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use telegrafo::{
    AnswerCallbackQuery, BotCommand, Button, ChatAction, Client, CommandScope, Content,
    CreateForumTopic, DeleteMessage, EditForumTopic, EditMessageText, GetChat, GetFile,
    GetForumTopicIconStickers, GetMe, Keyboard, Message, Method, ParseMode, Reaction, ReplyMarkup,
    ReplyParameters, RichInput, SendChatAction, SendMessage, SendRichMessage, Sent,
    SetMessageReaction, SetMyCommands, Sticker, Update, User,
};
use ureq::unversioned::multipart::{Form, Part};

use crate::config::{Group, config};
use crate::web::Links;

/// An upload of a file is as large as the 50 MB Telegram accepts from a bot, over
/// whatever uplink the machine has.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(300);
/// The markdown extensions Telegram's dialect has.
const OPTIONS: Options = Options::ENABLE_TABLES
    .union(Options::ENABLE_STRIKETHROUGH)
    .union(Options::ENABLE_TASKLISTS);
/// The most documents Telegram groups into one album.
pub const ALBUM: usize = 10;
/// How long Telegram holds a poll open with nothing to report.
const POLL_SECONDS: u64 = 50;
/// Telegram keeps a rich message's rendered text up to about 35000 bytes of UTF-8,
/// dropping the rest unannounced, and rejects one rendering past 32768 characters.
/// Markup only lengthens a body, so a body within this many bytes renders within both.
pub const MAX_BYTES: usize = 32768;
/// Telegram rejects a rich message of more top-level blocks than this, with a list, a
/// table or a quotation counting as one.
pub const MAX_BLOCKS: usize = 500;
/// The longest placeholder Telegram shows in an input field.
const PLACEHOLDER_MAX: usize = 64;
/// The longest name Telegram gives a topic.
const TOPIC_NAME_MAX: usize = 128;
/// What the daemon leaves on a message whose text reached a session's input box.
const ACKNOWLEDGED: &str = "👾";
/// What a cut body ends with.
pub const ELLIPSIS: char = '\u{2026}';

/// The name a body too long for a rich message is posted under, whose extension has
/// a client render it as markdown in its own browser.
const FILE_NAME: &str = "message.md";

/// A message as a rich message's markdown, and the HTML caption it carries as a
/// markdown file once the markdown no longer `fits` a rich message.
pub struct Post {
    pub markdown: String,
    pub caption: String,
}

/// Whether a message reaches the phone with a sound.
#[derive(Clone, Copy)]
pub enum Sound {
    Ring,
    Silent,
}

/// A chat, and the topic in it when the chat is split into topics. Klaŭdo sends every
/// message to both, since a message sent to no topic lands outside every topic when it
/// replies to none, and a reply sent to a topic other than its message's loses the
/// reply.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    pub chat: i64,
    pub topic: Option<i64>,
}

impl Place {
    /// The link opening this topic, which Telegram gives only a group's topics.
    pub fn link(self) -> Option<String> {
        let group = self.chat.to_string();
        Some(format!(
            "https://t.me/c/{}/{}",
            group.strip_prefix("-100")?,
            self.topic?
        ))
    }

    fn of(message: &Message) -> Self {
        Self {
            chat: message.chat.id,
            topic: message.topic(),
        }
    }
}

/// A message to act on: where it was sent, and the guest who sent it, which is `None`
/// for the user.
pub struct Admitted {
    pub place: Place,
    pub guest: Option<Guest>,
}

/// A person besides the user, answered in the groups that list them, on the sessions of
/// their projects.
#[derive(Clone)]
pub struct Guest {
    pub id: i64,
    /// How the guest signs their messages.
    pub name: String,
}

pub struct Telegram {
    client: Client,
    user_id: i64,
    /// The groups of the config. The sessions of every other directory post in the
    /// user's private chat.
    groups: &'static [Group],
}

impl Telegram {
    pub fn new() -> Self {
        let config = config();
        Self {
            client: Client::new(&config.api_base, &config.token),
            user_id: config.user,
            groups: &config.chats,
        }
    }

    /// The id of the message it left in the chat, which is what a later message replies
    /// to.
    pub fn send(
        &self,
        place: Place,
        markdown: &str,
        sound: Sound,
        reply_to: Option<i64>,
    ) -> Option<i64> {
        self.call(&rich(place, markdown, sound, reply_to))
            .map(|sent| sent.id)
    }

    /// Sends `post` as a rich message where it fits one, and otherwise as a markdown
    /// file, so a long body reaches the chat whole.
    pub fn post(
        &self,
        place: Place,
        post: &Post,
        sound: Sound,
        reply_to: Option<i64>,
    ) -> Option<i64> {
        if fits(&post.markdown) {
            return self.send(place, &post.markdown, sound, reply_to);
        }
        let addressed = Addressed::new(place, reply_to);
        let sent = self
            .client
            .request::<Sent>("sendDocument", UPLOAD_TIMEOUT, |request| {
                let mut form = addressed
                    .form()
                    .text("caption", &post.caption)
                    .text("parse_mode", "HTML");
                if matches!(sound, Sound::Silent) {
                    form = form.text("disable_notification", "true");
                }
                request.send(form.part("document", file(post)?))
            });
        logged("sendDocument", sent).map(|sent| sent.id)
    }

    /// Replaces the markdown file a `post` went out as with what it holds now.
    pub fn refile(&self, chat: i64, message_id: i64, post: &Post) {
        let chat = chat.to_string();
        let message_id = message_id.to_string();
        let media = json!({
            "type": "document",
            "media": "attach://document",
            "caption": post.caption,
            "parse_mode": "HTML",
        })
        .to_string();
        let sent =
            self.client
                .request::<IgnoredAny>("editMessageMedia", UPLOAD_TIMEOUT, |request| {
                    let form = Form::new()
                        .text("chat_id", &chat)
                        .text("message_id", &message_id)
                        .text("media", &media)
                        .part("document", file(post)?);
                    request.send(form)
                });
        logged("editMessageMedia", sent);
    }

    /// A silent message the next message typed replies to, since clients open the reply
    /// box on it as it arrives, with `placeholder` in the input field. Telegram attaches
    /// that only to a message being sent.
    pub fn anchor(
        &self,
        place: Place,
        markdown: &str,
        placeholder: &str,
        reply_to: Option<i64>,
    ) -> Option<i64> {
        let placeholder: String = placeholder.chars().take(PLACEHOLDER_MAX).collect();
        let body = SendRichMessage {
            reply_markup: Some(ReplyMarkup::ForceReply {
                force_reply: true,
                input_field_placeholder: &placeholder,
            }),
            ..rich(place, markdown, Sound::Silent, reply_to)
        };
        self.call(&body).map(|sent| sent.id)
    }

    /// A silent message removing the reply markup anchors left in `place`, which stays
    /// in effect only while the message does.
    pub fn unanchor(&self, place: Place, markdown: &str) -> Option<i64> {
        let body = SendRichMessage {
            reply_markup: Some(ReplyMarkup::RemoveKeyboard {
                remove_keyboard: true,
            }),
            ..rich(place, markdown, Sound::Silent, None)
        };
        self.call(&body).map(|sent| sent.id)
    }

    /// Posts files without a sound, under an HTML caption where one is given, since a
    /// document takes no rich message. More than one file is an album, whose first file
    /// alone carries the caption, so it is the one a reply reaches the session from.
    pub fn documents(
        &self,
        place: Place,
        paths: &[PathBuf],
        caption: Option<&str>,
        reply_to: Option<i64>,
    ) -> Option<()> {
        let addressed = Addressed::new(place, reply_to);
        let names: Vec<String> = (0..paths.len())
            .map(|index| format!("file{index}"))
            .collect();
        let media: Value = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mut item = json!({"type": "document", "media": format!("attach://{name}")});
                if let (0, Some(caption)) = (index, caption) {
                    item["caption"] = json!(caption);
                    item["parse_mode"] = json!("HTML");
                }
                item
            })
            .collect();
        let media = media.to_string();
        // An album takes two files or more.
        let method = if paths.len() == 1 {
            "sendDocument"
        } else {
            "sendMediaGroup"
        };
        let timeout = UPLOAD_TIMEOUT * u32::try_from(paths.len()).expect("an album's size");
        let sent = self
            .client
            .request::<IgnoredAny>(method, timeout, |request| {
                let mut form = addressed.form().text("disable_notification", "true");
                if let [path] = paths {
                    form = form.part("document", Part::file(path)?);
                    if let Some(caption) = caption {
                        form = form.text("caption", caption).text("parse_mode", "HTML");
                    }
                } else {
                    form = form.text("media", &media);
                    for (name, path) in names.iter().zip(paths) {
                        form = form.part(name, Part::file(path)?);
                    }
                }
                request.send(form)
            });
        logged(method, sent).map(drop)
    }

    /// A rich message with a button on each row, each `(label, data)`.
    pub fn buttoned(
        &self,
        place: Place,
        markdown: &str,
        sound: Sound,
        reply_to: Option<i64>,
        buttons: &[(String, String)],
    ) -> Option<i64> {
        let body = SendRichMessage {
            reply_markup: (!buttons.is_empty()).then(|| keyboard(buttons)),
            ..rich(place, markdown, sound, reply_to)
        };
        self.call(&body).map(|sent| sent.id)
    }

    /// Rewrites a message the daemon posted, for a segment that received more after it
    /// went out.
    pub fn edit(&self, chat: i64, message_id: i64, markdown: &str) {
        self.call(&EditMessageText {
            chat_id: chat,
            message_id,
            content: Content::Rich(RichInput::Markdown(markdown)),
            reply_markup: None,
        });
    }

    /// Opens a topic in `chat` under the start of `name`, and gives the id a message sent
    /// there names.
    pub fn topic(&self, chat: i64, name: &str) -> Option<i64> {
        let name: String = name.chars().take(TOPIC_NAME_MAX).collect();
        self.call(&CreateForumTopic {
            chat_id: chat,
            name: &name,
        })
        .map(|topic| topic.id)
    }

    /// The custom emoji Telegram offers as the icons of topics.
    pub fn icons(&self) -> Option<Vec<Sticker>> {
        self.call(&GetForumTopicIconStickers)
    }

    /// Shows the custom emoji `icon` as the icon of `topic`, or the default icon where
    /// `icon` is empty, and says whether the topic shows it now.
    pub fn mark(&self, chat: i64, topic: i64, icon: &str) -> bool {
        let body = EditForumTopic {
            chat_id: chat,
            message_thread_id: topic,
            icon_custom_emoji_id: icon,
        };
        match self.client.send(&body) {
            Ok(_) => true,
            // A forum refuses the icon a topic already shows, which a private chat takes.
            Err(telegrafo::Error::Rejected { description, .. })
                if description.contains("TOPIC_NOT_MODIFIED") =>
            {
                true
            }
            Err(error) => {
                log::error!("{}: {error}", EditForumTopic::NAME);
                false
            }
        }
    }

    /// Takes back a message the daemon posted, which is how the one showing a turn's
    /// last segment goes once the answer repeating it is in the chat.
    pub fn delete(&self, chat: i64, message_id: i64) {
        self.call(&DeleteMessage {
            chat_id: chat,
            message_id,
        });
    }

    /// Marks a message as carried out, such as a prompt typed into a terminal, which
    /// tells its sender it was accepted before anything else answers it.
    pub fn acknowledge(&self, chat: i64, message_id: i64) {
        self.call(&SetMessageReaction {
            chat_id: chat,
            message_id,
            reaction: &[Reaction::Emoji {
                emoji: ACKNOWLEDGED,
            }],
        });
    }

    /// Shows the bot as typing in `place`, in the chat list too, which is how a topic
    /// with a turn running stands out without being opened.
    pub fn typing(&self, place: Place) {
        self.call(&SendChatAction {
            chat_id: place.chat,
            message_thread_id: place.topic,
            action: ChatAction::Typing,
        });
    }

    /// Where a turn of the project at `dir` goes when nobody asked for it from the chat.
    pub fn chat(&self, dir: &Path) -> i64 {
        self.group(dir).map_or(self.user_id, |group| group.id)
    }

    fn group(&self, dir: &Path) -> Option<&Group> {
        group(self.groups, dir)
    }

    /// Whether the sessions in `dir` are open to the guest `guest`.
    pub fn admits(&self, guest: i64, dir: &Path) -> bool {
        self.group(dir)
            .is_some_and(|group| group.guests.contains(&guest))
    }

    /// Who sent a message the chat sent and where, when it is one to act on: the user's
    /// own, sent in a group of the config or in the user's private chat with the bot, whose id
    /// is the user's, or a guest's, sent in a group that lists them.
    pub fn accepts(&self, sender: Option<&User>, message: &Message) -> Option<Admitted> {
        let place = Place::of(message);
        let guest = self.guest(sender?).ok()?;
        let group = self.groups.iter().find(|group| group.id == place.chat);
        let answered = match (&guest, group) {
            (None, _) => group.is_some() || place.chat == self.user_id,
            (Some(guest), Some(group)) => group.guests.contains(&guest.id),
            (Some(_), None) => false,
        };
        answered.then_some(Admitted { place, guest })
    }

    /// `person` as a guest of some group, `None` for the user, or why the daemon answers
    /// neither.
    pub fn guest(&self, person: &User) -> Result<Option<Guest>, &'static str> {
        if person.id == self.user_id {
            Ok(None)
        } else if self
            .groups
            .iter()
            .any(|group| group.guests.contains(&person.id))
        {
            Ok(Some(Guest {
                id: person.id,
                name: name(person),
            }))
        } else {
            Err("this is not open to you")
        }
    }

    /// A plain message with a button on each row, each button carrying `(label, data)`.
    /// The menu is what to pick from, so it arrives without a sound.
    pub fn menu(&self, place: Place, text: &str, buttons: &[(String, String)]) -> Option<i64> {
        let body = SendMessage {
            disable_notification: true,
            reply_markup: Some(keyboard(buttons)),
            ..SendMessage::new(place.chat, place.topic, text)
        };
        self.call(&body).map(|sent| sent.id)
    }

    /// A silent message in Telegram's HTML, for what markdown has no syntax for, such as a
    /// time each reader's client writes in their own zone.
    pub fn html(&self, place: Place, html: &str, reply_to: i64) -> Option<i64> {
        let body = SendMessage {
            parse_mode: Some(ParseMode::Html),
            disable_notification: true,
            reply_parameters: Some(replying(reply_to)),
            ..SendMessage::new(place.chat, place.topic, html)
        };
        self.call(&body).map(|sent| sent.id)
    }

    /// Rewrites a menu into the next choice it leads to.
    pub fn remenu(&self, chat: i64, message_id: i64, text: &str, buttons: &[(String, String)]) {
        self.call(&EditMessageText {
            chat_id: chat,
            message_id,
            content: Content::Text(text),
            reply_markup: Some(keyboard(buttons)),
        });
    }

    /// Stops the client's progress bar on a pressed button, which it shows until this.
    pub fn answer(&self, query: &str) {
        self.call(&AnswerCallbackQuery {
            callback_query_id: query,
        });
    }

    /// Lists `commands` in the command menu of every chat Klaŭdo answers the user in, and
    /// `guests` in each guest's menu of each group that lists them, each shown to that
    /// person alone.
    pub fn register(&self, commands: &[(&str, &str)], guests: &[(&str, &str)]) {
        let (commands, guests) = (bot_commands(commands), bot_commands(guests));
        let mut scopes = vec![(
            CommandScope::Chat {
                chat_id: self.user_id,
            },
            &commands,
        )];
        for group in self.groups {
            let member = |user_id| CommandScope::ChatMember {
                chat_id: group.id,
                user_id,
            };
            scopes.push((member(self.user_id), &commands));
            scopes.extend(group.guests.iter().map(|&guest| (member(guest), &guests)));
        }
        for (scope, commands) in scopes {
            self.call(&SetMyCommands { commands, scope });
        }
    }

    /// The bot itself.
    pub fn me(&self) -> Option<User> {
        self.call(&GetMe)
    }

    /// The chats Klaŭdo posts in that are split into topics: the private chat where the
    /// bot has topic mode on, and each group of the config that is a forum. `None` while
    /// Telegram is out of reach.
    pub fn topical(&self, bot: &User) -> Option<Vec<i64>> {
        let mut topical = Vec::new();
        if bot.has_topics_enabled {
            topical.push(self.user_id);
        }
        for group in self.groups {
            if self.call(&GetChat { chat_id: group.id })?.is_forum {
                topical.push(group.id);
            }
        }
        Some(topical)
    }

    /// One long poll for what the chat has sent since `offset`.
    pub fn updates(&self, offset: i64) -> Option<Vec<Update>> {
        logged("getUpdates", self.client.get_updates(offset, POLL_SECONDS))
    }

    /// Saves the file Telegram names `file_id` as `to`.
    pub fn save(&self, file_id: &str, to: &Path) -> Result<(), String> {
        let file = self
            .client
            .send(&GetFile { file_id })
            .map_err(|error| error.to_string())?;
        let path = file.file_path.ok_or("Telegram gave no path to download")?;
        self.client
            .download(&path, to)
            .map_err(|error| error.to_string())
    }

    fn call<M: Method>(&self, body: &M) -> Option<M::Response> {
        logged(M::NAME, self.client.send(body))
    }
}

fn bot_commands<'a>(commands: &[(&'a str, &'a str)]) -> Vec<BotCommand<'a>> {
    commands
        .iter()
        .map(|&(command, description)| BotCommand {
            command,
            description,
        })
        .collect()
}

/// A call that failed on every attempt worth making costs its message alone.
fn logged<R>(method: &str, result: Result<R, telegrafo::Error>) -> Option<R> {
    result
        .inspect_err(|error| log::error!("{method}: {error}"))
        .ok()
}

fn rich(place: Place, markdown: &str, sound: Sound, reply_to: Option<i64>) -> SendRichMessage<'_> {
    SendRichMessage {
        disable_notification: matches!(sound, Sound::Silent),
        reply_parameters: reply_to.map(replying),
        ..SendRichMessage::new(place.chat, place.topic, RichInput::Markdown(markdown))
    }
}

fn keyboard(buttons: &[(String, String)]) -> ReplyMarkup<'static> {
    let inline_keyboard = buttons
        .iter()
        .map(|(label, data)| {
            vec![Button {
                text: label.clone(),
                callback_data: Some(data.clone()),
            }]
        })
        .collect();
    ReplyMarkup::Keyboard(Keyboard { inline_keyboard })
}

/// A prompt the user deleted must not take the answer to it down as well.
fn replying(message_id: i64) -> ReplyParameters {
    ReplyParameters {
        message_id,
        allow_sending_without_reply: true,
    }
}

/// Where an upload goes, as the fields of its form.
struct Addressed {
    chat: String,
    topic: Option<String>,
    reply: Option<String>,
}

impl Addressed {
    fn new(place: Place, reply_to: Option<i64>) -> Self {
        Self {
            chat: place.chat.to_string(),
            topic: place.topic.map(|topic| topic.to_string()),
            reply: reply_to.map(|message_id| {
                serde_json::to_string(&replying(message_id)).expect("reply parameters")
            }),
        }
    }

    fn form(&self) -> Form<'_> {
        let mut form = Form::new().text("chat_id", &self.chat);
        if let Some(topic) = &self.topic {
            form = form.text("message_thread_id", topic);
        }
        if let Some(reply) = &self.reply {
            form = form.text("reply_parameters", reply);
        }
        form
    }
}

/// The markdown file a post too long for a rich message goes as.
fn file(post: &Post) -> Result<Part<'_>, ureq::Error> {
    Part::bytes(post.markdown.as_bytes())
        .file_name(FILE_NAME)
        .mime_str("text/markdown")
}

/// Whether Telegram takes `markdown` as a rich message whole. Its blocks are counted by
/// `pulldown_cmark`, which splits a `<details>` holding blank lines into several, so a
/// body heavy with those goes as a file before it has to.
pub fn fits(markdown: &str) -> bool {
    markdown.len() <= MAX_BYTES && blocks(markdown) <= MAX_BLOCKS
}

pub fn blocks(markdown: &str) -> usize {
    let mut depth = 0usize;
    let mut blocks = 0;
    for event in Parser::new_ext(markdown, OPTIONS) {
        match event {
            Event::Start(_) => {
                blocks += usize::from(depth == 0);
                depth += 1;
            }
            Event::End(_) => depth -= 1,
            Event::Rule => blocks += usize::from(depth == 0),
            _ => {}
        }
    }
    blocks
}

/// `markdown` from Claude Code, escaped where Telegram reads it differently. Telegram
/// opens a heading at a `#` that starts a line even with no space after it, so such a `#`
/// in text is escaped. With `links`, an inline link to a file opens it in the Mini App.
pub fn rich_markdown(markdown: &str, links: Option<&Links>) -> String {
    let destinations: Vec<_> = Parser::new_ext(markdown, OPTIONS)
        .filter_map(|event| match event {
            Event::Start(Tag::Link {
                link_type: LinkType::Inline,
                dest_url,
                ..
            }) => Some(dest_url),
            _ => None,
        })
        .collect();
    let destinations: Vec<&str> = destinations.iter().map(AsRef::as_ref).collect();
    let mut opened = links
        .map_or_default(|links| links.files(&destinations))
        .into_iter();
    let mut written = String::with_capacity(markdown.len());
    let mut copied = 0;
    let mut line_start = false;
    // The Mini App link of the file link being read, and where its text has reached.
    let mut opening: Option<(String, usize)> = None;
    for (event, range) in Parser::new_ext(markdown, OPTIONS).into_offset_iter() {
        if line_start
            && matches!(event, Event::Text(_))
            && markdown[range.start..].starts_with('#')
            && !markdown[..range.start].ends_with('\\')
        {
            written.push_str(&markdown[copied..range.start]);
            written.push('\\');
            copied = range.start;
        }
        line_start = matches!(
            event,
            Event::Start(Tag::Paragraph | Tag::Item | Tag::TableCell)
                | Event::SoftBreak
                | Event::HardBreak
        );
        match event {
            Event::Start(Tag::Link {
                link_type: LinkType::Inline,
                ..
            }) => {
                opening = opened.next().flatten().map(|link| (link, range.start + 1));
            }
            Event::End(TagEnd::Link) => {
                if let Some((link, text_end)) = opening.take()
                    && let Some(destination) = destination(markdown, text_end)
                {
                    written.push_str(&markdown[copied..destination.start]);
                    written.push_str(&link);
                    copied = destination.end;
                }
            }
            _ => {
                if let Some((_, text_end)) = &mut opening {
                    *text_end = range.end.max(*text_end);
                }
            }
        }
    }
    written.push_str(&markdown[copied..]);
    written
}

/// Where the destination of an inline link is written, for a link whose text ends at
/// `text_end`: inside `<` and `>`, or up to the first unescaped space or unbalanced `)`.
fn destination(markdown: &str, text_end: usize) -> Option<Range<usize>> {
    let rest = markdown.get(text_end..)?.strip_prefix("](")?;
    let start = markdown.len() - rest.trim_start().len();
    let rest = &markdown[start..];
    if rest.starts_with('<') {
        return Some(start..start + rest.find('>')? + 1);
    }
    let mut depth = 0usize;
    let mut escaped = false;
    for (index, c) in rest.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth == 0 => return Some(start..start + index),
            ')' => depth -= 1,
            c if c.is_whitespace() => return Some(start..start + index),
            _ => {}
        }
    }
    None
}

/// The group listing the deepest project that holds `dir`, compared by whole components.
fn group<'a>(groups: &'a [Group], dir: &Path) -> Option<&'a Group> {
    groups
        .iter()
        .flat_map(|group| group.projects.iter().map(move |project| (project, group)))
        .filter(|(project, _)| dir.starts_with(project))
        .max_by_key(|(project, _)| project.components().count())
        .map(|(_, group)| group)
}

/// How a person signs their messages in Telegram.
fn name(user: &User) -> String {
    match &user.last_name {
        Some(last) => format!("{} {last}", user.first_name),
        None => user.first_name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rich_message_holds_500_top_level_blocks_however_deep_they_nest() {
        let paragraphs = |count: usize| vec!["p"; count].join("\n\n");
        assert!(fits(&paragraphs(MAX_BLOCKS)));
        assert!(!fits(&paragraphs(MAX_BLOCKS + 1)));
        assert!(!fits(&format!("{}\n\n---", paragraphs(MAX_BLOCKS))));
        let list = "- a\n  - b\n\n  c\n".repeat(600);
        let table = format!("| a |\n|---|\n{}", "| r |\n".repeat(600));
        let quote = "> q\n>\n".repeat(600);
        let code = format!("```\n{}```", "\n\nl".repeat(600));
        assert_eq!(blocks(&[list, table, quote, code].join("\n\n")), 4);
    }

    #[test]
    fn a_hash_starting_a_line_of_text_is_kept_from_opening_a_heading() {
        assert_eq!(
            rich_markdown("#23 is fixed\nand #10\n#17 too\n\n- #20\n> #22", None),
            "\\#23 is fixed\nand #10\n\\#17 too\n\n- \\#20\n> \\#22"
        );
        let kept = "# Title\n\n\\#42 and `#x`\n\n```\n#!/bin/sh\n```\n\n| a |\n|---|\n| #1 |";
        assert_eq!(rich_markdown(kept, None), kept.replace("| #1", "| \\#1"));
    }

    #[test]
    fn an_inline_link_to_a_file_opens_it_in_the_mini_app() {
        let directory = tempfile::tempdir().expect("a directory");
        let lists = crate::web::Lists::new(directory.path().to_owned());
        let app = crate::web::App::new("b", std::sync::Arc::new(lists));
        let links = Links::new(Some(&app), "s", None);
        let opened = |destinations: &[&str]| -> Vec<String> {
            links
                .as_ref()
                .expect("links")
                .files(destinations)
                .into_iter()
                .flatten()
                .collect()
        };
        let answer = "See [`listen.rs:588`](src/listen.rs#L588) and [the *docs*]( <README.md> \"t\").\n\
                      [site](https://a.b) [ref][r] [](a(b)c.rs) ![shot](a.png)\n\n[r]: c.rs";
        let [listen, readme, paren] =
            opened(&["src/listen.rs#L588", "README.md", "https://a.b", "a(b)c.rs"])
                .try_into()
                .expect("a link to each file");
        assert_eq!(
            rich_markdown(answer, links.as_ref()),
            format!(
                "See [`listen.rs:588`]({listen}) and [the *docs*]( {readme} \"t\").\n\
                 [site](https://a.b) [ref][r] []({paren}) ![shot](a.png)\n\n[r]: c.rs",
            )
        );
        assert_eq!(rich_markdown(answer, None), answer);
        assert_eq!(
            rich_markdown("#1 [x](a.rs)", links.as_ref()),
            format!("\\#1 [x]({})", opened(&["a.rs"])[0])
        );
    }

    #[test]
    fn a_directory_belongs_to_the_group_of_the_deepest_project_holding_it() {
        let listing = |id: i64, projects: &[&str]| Group {
            id,
            projects: projects.iter().map(PathBuf::from).collect(),
            guests: Vec::new(),
        };
        let groups = [
            listing(-1001, &["/home/u/work", "/srv/bot/"]),
            listing(-1002, &["/home/u/work/api"]),
        ];
        let chat = |dir: &str| group(&groups, Path::new(dir)).map(|group| group.id);
        assert_eq!(chat("/home/u/work"), Some(-1001));
        assert_eq!(chat("/home/u/work/web"), Some(-1001));
        assert_eq!(chat("/srv/bot"), Some(-1001));
        assert_eq!(chat("/home/u/work/api"), Some(-1002));
        assert_eq!(chat("/home/u/work/api/src"), Some(-1002));
        assert_eq!(chat("/home/u/workshop"), None);
        assert_eq!(chat("/home/u"), None);
        assert!(group(&[], Path::new("/home/u/work")).is_none());
    }
}
