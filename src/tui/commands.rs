//! Slash command dispatch for the terminal interface.
use super::*;

impl App {
    pub(super) fn command(&mut self, name: &str, arg: &str) -> Result<(), String> {
        match name {
            "tools" | "run" | "exec" | "actions" | "audit" => self.tool_command(name, arg)?,
            "agent" | "agents" => self.task_command(name, arg)?,
            "pwd" => {
                let mut lines = vec![
                    self.working_dir
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|e| format!("Working folder unavailable: {e}")),
                    String::new(),
                    "Connected folders:".into(),
                ];
                if let Ok(store) = &self.folders {
                    lines.extend(store.roots.iter().map(|f| f.path.display().to_string()));
                }
                self.panel("Working directory", lines);
            }
            "name" | "team" => {
                let profile = self.profile.as_mut().map_err(|e| e.clone())?;
                if !arg.is_empty() {
                    if name == "name" {
                        profile.set_name(arg)?;
                    } else {
                        profile.set_team(arg)?;
                    }
                }
                self.status = format!(
                    "Name: {} · Team: {} · display labels stay local.",
                    profile.name,
                    if profile.team.is_empty() {
                        "none"
                    } else {
                        &profile.team
                    }
                );
            }
            "select" => self.toggle_selection(),
            "connect" | "disconnect" | "folders" | "files" => self.folder_command(name, arg)?,
            "attach" => {
                if arg.is_empty() {
                    return Err("Use /attach PATH, or drag a file into the composer.".into());
                }
                self.attach_text_in_background(arg.to_string())?;
            }
            "attachments" => self.panel(
                "Staged attachments · /detach NUMBER or /detach all",
                self.attachments
                    .iter()
                    .enumerate()
                    .map(|(i, f)| {
                        format!(
                            "{}  {} · {} · {} KiB encoded",
                            i + 1,
                            f.name,
                            f.kind,
                            f.data.len() / 1024
                        )
                    })
                    .collect(),
            ),
            "detach" => {
                if arg == "all" {
                    self.attachments.clear();
                } else {
                    let index = arg
                        .parse::<usize>()
                        .ok()
                        .filter(|n| *n > 0 && *n <= self.attachments.len())
                        .ok_or("Use /detach NUMBER from /attachments, or /detach all.")?;
                    self.attachments.remove(index - 1);
                }
                self.status = "Staged attachments updated.".into();
            }
            "key" => {
                if !arg.is_empty() {
                    return Err("Type /key alone, then paste into the masked field.".into());
                }
                self.key_mode = true;
                self.key_for = organize_view::KeyFor::Chat;
                self.input.clear();
                self.status = match self.args.interface {
                    InterfaceKind::OpenRouter => {
                        "Paste your OpenRouter API key. Enter saves; Esc cancels.".into()
                    }
                    InterfaceKind::OpenAI => {
                        "Paste your OpenAI API key. Enter saves; Esc cancels.".into()
                    }
                    InterfaceKind::Compatible => {
                        "Paste the key for this endpoint. Enter saves; Esc cancels.".into()
                    }
                };
            }
            "interface" => self.set_interface(arg)?,
            "help" => {
                let mut lines = vec![
                    "COMMANDS — use ↑/↓ to scroll; Esc to return".into(),
                    String::new(),
                ];
                for (n, a, d) in COMMANDS {
                    lines.push(format!("/{n} {a}"));
                    lines.push(format!("  {d}"));
                }
                lines.extend([
                    String::new(),
                    "Enter send · Ctrl+J or Alt+Enter newline · Ctrl+U clear draft".into(),
                    "Ctrl+K deletes to the end of the line · Ctrl+L redraws the screen".into(),
                    "Drag over chat text · click [Copy selection] or Ctrl+Y".into(),
                    "Esc clears a selection · F2 uses native terminal selection".into(),
                    "Ctrl+C stop; press again to request closing".into(),
                    "Shift+Tab switches tools between ask and auto".into(),
                    "At a review: Y runs once · A approves this and the rest · N, Enter, or Esc declines".into(),
                    "/local finds Ollama, LM Studio, llama.cpp, and other servers on this computer".into(),
                    "In a peer room, Enter talks to people; arrows move ASCII art.".into(),
                    "// starts a message with a literal slash".into(),
                ]);
                self.panel("Help", lines);
            }
            "new" => self.new_chat(),
            "chats" => {
                let lines = self
                    .chats
                    .iter()
                    .enumerate()
                    .map(|(i, c)| format!("{}  {}  [{}]", i + 1, c.title, c.model))
                    .collect();
                self.panel("Conversations — /open NUMBER", lines);
            }
            "open" => {
                let n = arg
                    .parse::<usize>()
                    .map_err(|_| "Use /open NUMBER from /chats.")?;
                if n == 0 || n > self.chats.len() {
                    return Err("Conversation number is out of range.".into());
                }
                history::ensure_loaded(&mut self.chats[n - 1])?;
                self.agents_view = false;
                self.active = n - 1;
                self.args.model = self.chats[self.active].model.clone();
                self.agents_view = false;
                self.panel = None;
                self.scroll_anchor = None;
                self.scroll_back = 0;
                self.status = format!("Opened {}", self.chats[self.active].title);
            }
            "rename" => {
                if arg.is_empty() {
                    return Err("Use /rename TITLE.".into());
                }
                self.chats[self.active].title = clean(arg).chars().take(80).collect();
                self.status = "Conversation renamed.".into();
                self.save();
            }
            "delete" | "clear" => {
                if arg != "confirm" {
                    return Err(format!(
                        "Use /{name} confirm to {} this conversation.",
                        if name == "delete" { "delete" } else { "clear" }
                    ));
                }
                // Remove the saved copy even if /history off was used later
                // in this session; a deleted chat must not return on restart.
                if let Some(dir) = self.history_dir.clone().or_else(history::dir) {
                    let p = dir.join(format!("{}.json", self.chats[self.active].id));
                    match fs::remove_file(p) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e.to_string()),
                    }
                }
                if name == "delete" {
                    self.chats.remove(self.active);
                    if self.chats.is_empty() {
                        self.chats.push(Conversation::new(&self.args.model));
                    }
                    self.active = self.active.min(self.chats.len() - 1);
                    let _ = history::ensure_loaded(&mut self.chats[self.active]);
                    self.args.model = self.chats[self.active].model.clone();
                } else {
                    self.chats[self.active] = Conversation::new(&self.args.model);
                }
                self.agents_view = false;
                self.panel = None;
                self.scroll_anchor = None;
                self.scroll_back = 0;
                self.status = format!(
                    "Conversation {}.",
                    if name == "delete" {
                        "deleted"
                    } else {
                        "cleared"
                    }
                );
            }
            "copy" => self.copy(arg)?,
            "export" => {
                if arg.is_empty() {
                    return Err(
                        "Use /export PATH.md. Existing files will not be overwritten.".into(),
                    );
                }
                // Accept ~, quotes, and escaped spaces like /attach and /connect.
                let paths = crate::attachments::path_tokens(arg)?;
                let [path] = paths.as_slice() else {
                    return Err("Use /export with one path; quote a path that has spaces.".into());
                };
                let mut options = fs::OpenOptions::new();
                options.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut f = options
                    .open(path)
                    .map_err(|e| format!("Cannot export to {}: {e}", path.display()))?;
                f.write_all(self.transcript().as_bytes())
                    .map_err(|e| e.to_string())?;
                self.status = format!("Exported to {}", path.display());
            }
            "save" => {
                if self.history_dir.is_none() {
                    return Err("History saving is off. Use /history on first.".into());
                }
                self.status = "Conversation saved.".into();
                self.save();
            }
            "history" => {
                match arg {
                    "on" => {
                        self.history_dir = history::dir();
                        self.args.no_history = false;
                    }
                    "off" => {
                        self.history_dir = None;
                        self.args.no_history = true;
                    }
                    "" => {}
                    _ => return Err("Use /history on or /history off.".into()),
                }
                self.status = format!(
                    "History saving: {}",
                    if self.history_dir.is_some() {
                        "on"
                    } else {
                        "off"
                    }
                );
            }
            "tokens" => {
                if !arg.is_empty() {
                    self.args.max_tokens = arg
                        .parse::<u32>()
                        .ok()
                        .filter(|v| *v > 0)
                        .ok_or("Token limit must be a positive integer.")?;
                }
                self.status = if self.args.interface.extensions() {
                    format!(
                        "Output limit: {} tokens. Your key's dollar limit is configured in OpenRouter.",
                        self.args.max_tokens
                    )
                } else {
                    format!(
                        "Output limit: {} tokens. The token cap is not a dollar budget.",
                        self.args.max_tokens
                    )
                };
            }
            "timeout" => {
                if !arg.is_empty() {
                    self.args.timeout = arg
                        .parse::<u64>()
                        .ok()
                        .filter(|v| *v > 0 && *v <= 3600)
                        .ok_or("Timeout must be 1–3600 seconds.")?;
                }
                self.status = format!("Request timeout: {} seconds", self.args.timeout);
            }
            "system" => {
                match arg {
                    "" => {}
                    "off" => self.args.system = None,
                    _ => self.args.system = Some(arg.into()),
                }
                self.panel(
                    "System instruction",
                    vec![
                        self.args
                            .system
                            .clone()
                            .unwrap_or_else(|| "No system instruction set.".into()),
                    ],
                );
            }
            "model" => {
                if arg.is_empty() {
                    self.open_picker(Picker::Models, "");
                    if self.models.is_empty() {
                        self.load_models();
                    }
                } else {
                    let id = if let Ok(n) = arg.parse::<usize>() {
                        let model = self
                            .models
                            .get(n.saturating_sub(1))
                            .filter(|_| n > 0)
                            .cloned()
                            .ok_or("Use a number shown in /models or /local.")?;
                        if let Some((server, base)) = &model.server {
                            return self.use_local_model(&model.id, server, base);
                        }
                        model.id
                    } else {
                        arg.into()
                    };
                    crate::interface::check_model_id(self.args.interface, &id)?;
                    if self.models.iter().any(|m| m.id == id && !m.supports_chat()) {
                        return Err("This model uses a specialized endpoint, not text chat. Choose a chat model.".into());
                    }
                    if self.args.model == id {
                        self.status =
                            "This model is already selected; conversation preserved.".into();
                        return Ok(());
                    }
                    self.args.model = id;
                    let draft = self.input.value();
                    let attachments = std::mem::take(&mut self.attachments);
                    self.new_chat();
                    self.input.set(&draft);
                    self.attachments = attachments;
                    self.status = format!(
                        "Selected {}. New conversation started; no prompt sent.",
                        self.args.model
                    );
                }
            }
            "models" => {
                // A list from /local belongs to local servers; list this
                // interface's own models instead.
                if self.models.first().is_some_and(|m| m.server.is_some()) {
                    self.models.clear();
                }
                self.open_picker(Picker::Models, arg);
                if self.models.is_empty() {
                    self.load_models();
                }
            }
            "local" => {
                if !arg.is_empty() {
                    return Err("Type /local alone.".into());
                }
                if self.pending.is_some() {
                    return Err("A request is active. Ctrl+C stops it.".into());
                }
                self.find_local_models();
            }
            "turns" => {
                if !arg.is_empty() {
                    self.args.max_turns = arg
                        .parse::<u32>()
                        .ok()
                        .filter(|n| (1..=1000).contains(n))
                        .ok_or("Use /turns with a number from 1 to 1000.")?;
                }
                self.status = format!(
                    "One request may use up to {} model turns. Ask checks in every {}; Auto keeps going.",
                    self.args.max_turns,
                    chat::CHECK_IN_TURNS
                );
            }
            "web" => self.web_command(arg)?,
            "organize" => self.organize_command(arg)?,
            "status" => self.panel(
                "Session settings",
                vec![
                    format!(
                        "Chat interface: {}{}",
                        self.args.interface.label(),
                        self.args
                            .base_url
                            .as_deref()
                            .map(|url| if crate::local::is_loopback(url) {
                                format!(" · {url} (this computer)")
                            } else {
                                format!(" · {url}")
                            })
                            .unwrap_or_default()
                    ),
                    format!("Model: {}", self.args.model),
                    format!(
                        "Local tools: {}",
                        match self.args.tools {
                            crate::ToolsSetting::Ask => {
                                "ask (each change and command waits for Y; Shift+Tab for auto)"
                            }
                            crate::ToolsSetting::Auto => {
                                "auto (changes and commands run without review; Shift+Tab for ask)"
                            }
                            crate::ToolsSetting::Off => "off",
                        }
                    ),
                    format!(
                        "Model turns per request: up to {} (Ask checks in every {})",
                        self.args.max_turns,
                        chat::CHECK_IN_TURNS
                    ),
                    format!(
                        "Web search: {}",
                        match self.args.web_search() {
                            Ok(crate::WebSearch::Off) => "off".to_string(),
                            Ok(crate::WebSearch::Hosted) => {
                                "on, OpenRouter's hosted search (charges may apply)".to_string()
                            }
                            Ok(crate::WebSearch::Pitty(provider)) => {
                                format!("on, {} ({})", provider.label(), provider.destination())
                            }
                            Err(error) => format!("unavailable: {error}"),
                        }
                    ),
                    format!(
                        "Organize: {}",
                        match self.organize_on() {
                            Some(connection) => format!(
                                "on, as {} at {}. What the model would send there waits for Y in ask",
                                connection.agent(),
                                connection.host()
                            ),
                            None => "off (/organize lists the work assigned to Pitty)".into(),
                        }
                    ),
                    format!("Output limit: {} tokens", self.args.max_tokens),
                    format!("Timeout: {} seconds", self.args.timeout),
                    format!("Messages: {}", self.chats[self.active].messages.len()),
                    format!(
                        "Saved history: {}",
                        self.history_dir
                            .as_ref()
                            .map_or("off".into(), |d| d.display().to_string())
                    ),
                    "Interface: Pitty (Rust, zero dependencies)".into(),
                    "Commands and validation: embedded Rust WebAssembly".into(),
                ],
            ),
            "theme" => {
                self.theme = match arg {
                    "auto" => Theme::Auto,
                    "light" => Theme::Light,
                    "dark" => Theme::Dark,
                    "" => {
                        self.status = "Themes: /theme auto, /theme light, /theme dark".into();
                        return Ok(());
                    }
                    _ => return Err("Use /theme auto, light, or dark.".into()),
                };
                self.status = format!("Theme: {arg}");
            }
            "sidebar" => {
                self.sidebar = match arg {
                    "show" => true,
                    "hide" => false,
                    "" => !self.sidebar,
                    _ => return Err("Use /sidebar show or hide.".into()),
                };
                self.status = "Layout updated.".into();
            }
            "mouse" => {
                self.args.no_mouse = match arg {
                    "on" => false,
                    "off" => true,
                    "" => !self.args.no_mouse,
                    _ => return Err("Use /mouse on or /mouse off.".into()),
                };
                self.status = if self.args.no_mouse { "Mouse reporting off. Native selection enabled; PgUp/PgDn scroll chat." } else { "Mouse scrolling on. Scroll over the chat; /mouse off restores native selection." }.into();
            }
            "compact" => {
                self.compact = match arg {
                    "on" => true,
                    "off" => false,
                    "" => !self.compact,
                    _ => return Err("Use /compact on or off.".into()),
                };
                self.status = "Message spacing updated.".into();
            }
            "top" => {
                self.scroll_anchor = None;
                self.scroll_back = usize::MAX;
            }
            "bottom" => {
                self.scroll_anchor = None;
                self.scroll_back = 0;
            }
            "search" => {
                if arg.is_empty() {
                    return Err("Use /search WORDS.".into());
                }
                let query = arg.to_lowercase();
                let lines = self.chats[self.active]
                    .messages
                    .iter()
                    .enumerate()
                    .filter(|(_, m)| m.content.to_lowercase().contains(&query))
                    .map(|(i, m)| format!("Message {} · {}\n{}", i + 1, m.role, clean(&m.content)))
                    .collect();
                self.panel("Search results", lines);
            }
            "retry" => {
                if self.sent.is_empty() {
                    return Err("No previous prompt to retry.".into());
                }
                self.input.set(&if self.sent.starts_with('/') {
                    format!("/{}", self.sent)
                } else {
                    self.sent.clone()
                });
                self.send();
            }
            "peer" => self.peer_command(arg)?,
            "quit" => self.confirm_quit = true,
            _ => return Err("Unknown command. Use /help.".into()),
        }
        Ok(())
    }
}
