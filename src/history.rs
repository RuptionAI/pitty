//! Saved conversations: one owner-only JSON file each, shared by the terminal
//! chat and by sessions held over the Agent Client Protocol (`acp`).
use pitty_core::{MODEL, Message};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// The largest saved conversation that is read back.
const FILE_LIMIT: u64 = 92_274_688;
const INDEX_FILE: &str = ".index.json";
const INDEX_LIMIT: u64 = 4 * 1024 * 1024;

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
    /// Present for lazily indexed history entries whose messages have not yet
    /// been loaded from disk. Hydrated on `/open`.
    #[serde(skip)]
    pub unloaded: Option<PathBuf>,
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
            unloaded: None,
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

/// Metadata-only projection used to index saved conversations without
/// allocating message bodies or base64 attachments in memory.
#[derive(Deserialize)]
struct ConversationSummary {
    id: String,
    title: String,
    updated: u128,
    #[serde(default = "default_model")]
    model: String,
    #[serde(default)]
    agent_name: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
struct IndexEntry {
    size: u64,
    modified_ns: u128,
    id: String,
    title: String,
    updated: u128,
    model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_name: Option<String>,
}

fn modified_ns(meta: &fs::Metadata) -> u128 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn read_summary(path: &Path) -> Option<Conversation> {
    let file = open(path).ok()?;
    let meta = file.metadata().ok()?;
    if meta.len() > FILE_LIMIT {
        return None;
    }
    let reader = BufReader::new(file.take(FILE_LIMIT + 1));
    let summary: ConversationSummary = serde_json::from_reader(reader).ok()?;
    if !valid_id(&summary.id) {
        return None;
    }
    Some(Conversation {
        id: summary.id,
        title: summary.title,
        messages: Vec::new(),
        updated: summary.updated,
        model: summary.model,
        agent_name: summary.agent_name,
        actions: Vec::new(),
        unloaded: Some(path.to_path_buf()),
    })
}

fn load_index(dir: &Path) -> HashMap<String, IndexEntry> {
    let path = dir.join(INDEX_FILE);
    let Ok(file) = open(&path) else {
        return HashMap::new();
    };
    let Ok(meta) = file.metadata() else {
        return HashMap::new();
    };
    if meta.len() > INDEX_LIMIT {
        return HashMap::new();
    }
    serde_json::from_reader(BufReader::new(file.take(INDEX_LIMIT + 1))).unwrap_or_default()
}

fn save_index(dir: &Path, index: &HashMap<String, IndexEntry>) {
    let path = dir.join(INDEX_FILE);
    let temp = dir.join(format!(".index.{}.{}.tmp", std::process::id(), now()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let Ok(mut file) = options.open(&temp) else {
        return;
    };
    let ok = serde_json::to_vec(index)
        .map_err(io::Error::other)
        .and_then(|bytes| file.write_all(&bytes))
        .and_then(|()| fs::rename(&temp, &path))
        .is_ok();
    if !ok {
        let _ = fs::remove_file(&temp);
    }
}

/// Load up to `limit` recent saved conversations as lightweight metadata
/// headers, using `.index.json` when file sizes and mtimes match so startup
/// avoids parsing megabytes of attachment-heavy JSON.
pub(crate) fn load_summaries(dir: &Path, limit: usize) -> Vec<Conversation> {
    let Ok(read_dir) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<(PathBuf, String, u64, u128)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.is_file() || meta.len() > FILE_LIMIT {
            continue;
        }
        files.push((path, name, meta.len(), modified_ns(&meta)));
    }
    files.sort_by_key(|(_, _, _, mtime)| std::cmp::Reverse(*mtime));

    let cached = load_index(dir);
    let mut next_index = HashMap::new();
    let mut index_changed = false;
    let mut chats = Vec::new();

    for (path, name, size, mtime) in files.into_iter().take(limit) {
        if let Some(entry) = cached.get(&name)
            && entry.size == size
            && entry.modified_ns == mtime
            && valid_id(&entry.id)
        {
            next_index.insert(name, entry.clone());
            chats.push(Conversation {
                id: entry.id.clone(),
                title: entry.title.clone(),
                messages: Vec::new(),
                updated: entry.updated,
                model: entry.model.clone(),
                agent_name: entry.agent_name.clone(),
                actions: Vec::new(),
                unloaded: Some(path),
            });
            continue;
        }
        if let Some(chat) = read_summary(&path) {
            index_changed = true;
            next_index.insert(
                name,
                IndexEntry {
                    size,
                    modified_ns: mtime,
                    id: chat.id.clone(),
                    title: chat.title.clone(),
                    updated: chat.updated,
                    model: chat.model.clone(),
                    agent_name: chat.agent_name.clone(),
                },
            );
            chats.push(chat);
        }
    }
    if index_changed || next_index.len() != cached.len() {
        save_index(dir, &next_index);
    }
    chats.sort_by_key(|c| c.updated);
    chats
}

/// Hydrate a lazily indexed conversation from disk if needed.
pub(crate) fn ensure_loaded(chat: &mut Conversation) -> Result<(), String> {
    let Some(path) = chat.unloaded.clone() else {
        return Ok(());
    };
    let (loaded, _) =
        read(&path).ok_or_else(|| format!("Could not read saved conversation {}.", chat.title))?;
    *chat = loaded;
    Ok(())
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
    fn lazy_summaries_index_and_hydrate_conversations() {
        let folder = Folder::new("lazy");
        let mut first = Conversation::new("fixture/model-a");
        first.title = "First chat".into();
        first.messages.push(Message::user("Hello".into()));
        first.messages.push(assistant("World".into()));
        save(&folder.0, &first).unwrap();

        let summaries = load_summaries(&folder.0, 100);
        assert_eq!(summaries.len(), 1);
        assert_eq!(summaries[0].title, "First chat");
        assert_eq!(summaries[0].model, "fixture/model-a");
        assert!(summaries[0].messages.is_empty());
        assert!(summaries[0].unloaded.is_some());

        // Second load hits the .index.json cache.
        let mut cached = load_summaries(&folder.0, 100);
        assert_eq!(cached.len(), 1);
        assert_eq!(cached[0].id, first.id);
        ensure_loaded(&mut cached[0]).unwrap();
        assert!(cached[0].unloaded.is_none());
        assert_eq!(cached[0].messages.len(), 2);
        assert_eq!(cached[0].messages[1].content, "World");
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
