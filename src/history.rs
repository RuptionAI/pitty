//! Saved conversations: one owner-only JSON file each, shared by the terminal
//! chat and by sessions held over the Agent Client Protocol (`acp`).
use pitty_core::{MODEL, Message};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// The largest saved conversation that is read back.
const FILE_LIMIT: u64 = 92_274_688;

/// A completed local action, as `/actions` lists it.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct ActionRecord {
    pub source: String,
    pub summary: String,
    pub output: String,
}
impl ActionRecord {
    pub fn new(source: String, summary: &str, output: &str) -> Self {
        Self {
            source,
            summary: summary.chars().take(4096).collect(),
            output: output.chars().take(16_384).collect(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Conversation {
    pub id: String,
    pub title: String,
    pub messages: Vec<Message>,
    pub updated: u128,
    #[serde(default = "default_model")]
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    #[serde(default)]
    pub actions: Vec<ActionRecord>,
}

fn default_model() -> String {
    MODEL.into()
}

pub(crate) fn now() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos()
}

/// `$XDG_DATA_HOME/pitty/chats`, or `~/.local/share/pitty/chats`.
pub(crate) fn dir() -> Option<PathBuf> {
    crate::paths::data_dir().map(|dir| dir.join("chats"))
}

/// Ids name files, so only digits and dashes are accepted.
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 80 && id.chars().all(|c| c.is_ascii_digit() || c == '-')
}

impl Conversation {
    pub fn new(model: &str) -> Self {
        let now = now();
        Self {
            id: format!("{now}-{}", std::process::id()),
            title: "New chat".into(),
            messages: vec![],
            updated: now,
            model: model.into(),
            agent_name: None,
            actions: Vec::new(),
        }
    }

    /// Keep the latest 256 records, including newly completed effects.
    pub fn record(&mut self, action: ActionRecord) {
        if self.actions.len() >= 256 {
            self.actions.remove(0);
        }
        self.actions.push(action);
    }

    /// Close a turn that ended without a reply, so the conversation can go on
    /// and the actions that did run stay in its context.
    fn recover(&mut self) {
        if self.messages.last().is_none_or(|m| m.role != "user") {
            return;
        }
        let mut recovered = "The previous request ended before its final reply.".to_string();
        if !self.actions.is_empty() {
            recovered.push_str("\n\nRecorded local actions:\n");
            for action in self.actions.iter().rev().take(16).rev() {
                recovered.push_str(&format!("\n{}\n{}\n", action.summary, action.output));
            }
        }
        self.messages.push(assistant(recovered));
    }
}

pub(crate) fn assistant(content: String) -> Message {
    let mut message = Message::user(content);
    message.role = "assistant".into();
    message
}

/// Open a regular file without following a link or waiting on a pipe.
pub(crate) fn open(path: &Path) -> io::Result<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(io::Error::other("not a regular history file"));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "macos")]
        const FLAGS: i32 = 0x4 | 0x100;
        #[cfg(target_os = "linux")]
        const FLAGS: i32 = 0x800 | 0x20000;
        options.custom_flags(FLAGS);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("history file changed type"));
    }
    Ok(file)
}

/// One saved conversation and its size on disk. Anything unreadable, too
/// large, or not a conversation is `None`.
pub(crate) fn read(path: &Path) -> Option<(Conversation, usize)> {
    let mut body = String::new();
    open(path)
        .ok()?
        .take(FILE_LIMIT + 1)
        .read_to_string(&mut body)
        .ok()?;
    if body.len() as u64 > FILE_LIMIT {
        return None;
    }
    let mut chat = serde_json::from_str::<Conversation>(&body).ok()?;
    if !valid_id(&chat.id) {
        return None;
    }
    chat.recover();
    Some((chat, body.len()))
}

/// The conversation saved under `id`, if there is one.
pub(crate) fn find(dir: &Path, id: &str) -> Option<Conversation> {
    if !valid_id(id) {
        return None;
    }
    read(&dir.join(format!("{id}.json")))
        .map(|(chat, _)| chat)
        .filter(|chat| chat.id == id)
}

/// Write the whole conversation to a new owner-only file, then move it into
/// place, so a crash never leaves half of one.
pub(crate) fn save(dir: &Path, chat: &Conversation) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", chat.id));
    let temp = dir.join(format!("{}.{}.{}.tmp", chat.id, std::process::id(), now()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&temp)?;
    let write = (|| -> io::Result<()> {
        file.write_all(&serde_json::to_vec_pretty(chat)?)?;
        file.sync_all()?;
        fs::rename(&temp, &path)
    })();
    if write.is_err() {
        let _ = fs::remove_file(&temp);
    }
    write
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "pitty-history-{name}-{}-{}",
                std::process::id(),
                now()
            ));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_saved_conversation_is_found_by_its_id_and_private() {
        let folder = Folder::new("find");
        let mut chat = Conversation::new("fixture/model");
        chat.messages.push(Message::user("Hello".into()));
        chat.messages.push(assistant("Hi.".into()));
        save(&folder.0, &chat).unwrap();
        let found = find(&folder.0, &chat.id).unwrap();
        assert_eq!(found.messages.len(), 2);
        assert_eq!(found.model, "fixture/model");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = folder.0.join(format!("{}.json", chat.id));
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // An id is a file name, so nothing that could leave the folder works.
        for id in ["", "../secrets", "1/2", "abc", "1-2\0", &"1".repeat(81)] {
            assert!(find(&folder.0, id).is_none(), "{id:?}");
        }
        assert!(find(&folder.0, "123-456").is_none());
    }

    #[test]
    fn an_unfinished_turn_is_closed_with_what_ran() {
        let folder = Folder::new("recover");
        let mut chat = Conversation::new("fixture/model");
        chat.messages.push(Message::user("Change the file".into()));
        chat.record(ActionRecord::new(
            "Pitty".into(),
            "Edit /w/a.txt",
            "Wrote 5 bytes.",
        ));
        save(&folder.0, &chat).unwrap();
        let found = find(&folder.0, &chat.id).unwrap();
        assert_eq!(found.messages.len(), 2);
        let last = found.messages.last().unwrap();
        assert_eq!(last.role, "assistant");
        assert!(last.content.contains("Edit /w/a.txt") && last.content.contains("Wrote 5 bytes."));
    }

    #[test]
    fn the_record_of_actions_is_bounded() {
        let mut chat = Conversation::new("fixture/model");
        for n in 0..300 {
            chat.record(ActionRecord::new("Pitty".into(), &n.to_string(), ""));
        }
        assert_eq!(chat.actions.len(), 256);
        assert_eq!(chat.actions.last().unwrap().summary, "299");
        let long = ActionRecord::new("Pitty".into(), &"s".repeat(9000), &"o".repeat(20_000));
        assert_eq!((long.summary.len(), long.output.len()), (4096, 16_384));
    }
}
