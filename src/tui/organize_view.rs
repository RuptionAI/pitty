//! `/organize`: the work assigned to Pitty in Organize by Hottub.
//!
//! Connecting and listing ask no model. Choosing a task puts it into the
//! composer as a message the user can read and change; Enter sends it.
use super::*;
use crate::organize::{Connection, Item, KEY_VAR, Work, check_key};

/// What the masked field saves.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyFor {
    Chat,
    Organize,
}

/// A connection or a new listing on its way.
pub(super) struct Opening {
    receiver: Receiver<Result<(Arc<Connection>, Work), String>>,
    cancel: Arc<AtomicBool>,
    /// A key typed just now, saved once Organize has accepted it.
    save: Option<String>,
    /// The task to stage instead of showing the list.
    task: Option<u64>,
}

impl App {
    /// The connection a new request may use.
    pub(super) fn organize_on(&self) -> Option<Arc<Connection>> {
        self.organize.clone().filter(|_| self.args.organize)
    }

    pub(super) fn organize_command(&mut self, arg: &str) -> Result<(), String> {
        match arg {
            "off" => {
                self.stop_organize();
                self.args.organize = false;
                self.status =
                    "Organize is off. The model no longer reads or writes there. /organize turns it on.".into();
                Ok(())
            }
            "key" => {
                self.ask_organize_key();
                Ok(())
            }
            "" | "on" => self.open_organize(None),
            task => match task.trim_start_matches('#').parse() {
                Ok(task) => self.open_organize(Some(task)),
                Err(_) => {
                    Err("Use /organize, /organize TASK, /organize key, or /organize off.".into())
                }
            },
        }
    }

    /// List what waits, connecting first when that is needed.
    pub(super) fn open_organize(&mut self, task: Option<u64>) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("A request is active. Ctrl+C stops it.".into());
        }
        if self.args.tools == crate::ToolsSetting::Off {
            return Err("Organize reaches the model as tools. /tools ask turns them on.".into());
        }
        if self.organize_opening.is_some() {
            return Ok(());
        }
        if let Some(connection) = self.organize.clone() {
            self.start_organize(None, task, move |cancel| {
                let work = connection.work(cancel)?;
                Ok((connection, work))
            });
            return Ok(());
        }
        let Some(key) = crate::secret(&self.args, KEY_VAR) else {
            self.organize_task = task;
            self.ask_organize_key();
            return Ok(());
        };
        self.connect_organize(key, false, task)
    }

    fn connect_organize(
        &mut self,
        key: String,
        save: bool,
        task: Option<u64>,
    ) -> Result<(), String> {
        let address = self.args.organize_address()?;
        self.start_organize(save.then(|| key.clone()), task, move |cancel| {
            let (connection, work) = Connection::open(&address, &key, cancel)?;
            Ok((Arc::new(connection), work))
        });
        Ok(())
    }

    fn start_organize(
        &mut self,
        save: Option<String>,
        task: Option<u64>,
        open: impl FnOnce(&Arc<AtomicBool>) -> Result<(Arc<Connection>, Work), String> + Send + 'static,
    ) {
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        std::thread::spawn(move || {
            let _ = sender.send(open(&flag));
        });
        self.organize_opening = Some(Opening {
            receiver,
            cancel,
            save,
            task,
        });
        self.status = "Asking Organize what waits… Ctrl+C stops.".into();
    }

    /// Forget a connection that is still on its way.
    pub(super) fn stop_organize(&mut self) {
        if let Some(opening) = self.organize_opening.take() {
            opening.cancel.store(true, Ordering::SeqCst);
        }
    }

    fn ask_organize_key(&mut self) {
        self.stop_organize();
        self.key_mode = true;
        self.key_for = KeyFor::Organize;
        self.panel = None;
        let draft = self.input.value();
        self.key_return = Some(draft).filter(|draft| !draft.is_empty());
        self.input.clear();
        self.status = "Paste the agent key from Organize (oak_…). An owner or admin of the workspace gives Pitty one there. Enter checks and saves it; Esc cancels.".into();
    }

    /// Enter in the masked field: Organize has to accept the key before it is
    /// saved, so a mistyped one is never kept.
    pub(super) fn save_organize_key(&mut self) -> Result<(), String> {
        let key = self.input.value().trim().to_string();
        check_key(&key)?;
        self.input.clear();
        self.key_mode = false;
        self.key_for = KeyFor::Chat;
        if let Some(draft) = self.key_return.take() {
            self.input.set(&draft);
        }
        let task = self.organize_task.take();
        self.connect_organize(key, true, task)
    }

    pub(super) fn receive_organize(&mut self) -> bool {
        let Some(opening) = &self.organize_opening else {
            return false;
        };
        let result = match opening.receiver.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => {
                Err("The connection to Organize stopped unexpectedly.".into())
            }
        };
        let Some(opening) = self.organize_opening.take() else {
            return false;
        };
        let (connection, work) = match result {
            Ok(opened) => opened,
            Err(error) => {
                self.status = error;
                return true;
            }
        };
        if let Some(key) = opening.save
            && let Err(error) = self.write_key(KEY_VAR, &key)
        {
            self.status = format!("Organize accepted the key, but it could not be saved: {error}");
            return true;
        }
        self.organize = Some(connection);
        self.args.organize = true;
        self.organize_items = work.items;
        match opening.task {
            Some(task) => self.stage_task(task),
            None => self.show_organize(),
        }
        true
    }

    /// Where the model's words come from, and so where what it reads goes.
    fn organize_reader(&self) -> String {
        match &self.args.base_url {
            Some(url) if crate::local::is_loopback(url) => "a model on this computer".into(),
            Some(url) => url.clone(),
            None => self.args.interface.error_label().into(),
        }
    }

    fn show_organize(&mut self) {
        let Some(connection) = &self.organize else {
            return;
        };
        if self.organize_items.is_empty() {
            let lines = vec![
                format!("Connected to {} as {}.", connection.host(), connection.agent()),
                String::new(),
                "Nothing is assigned to it yet. Assign it a task in Organize, then type /organize again.".into(),
                String::new(),
                format!(
                    "From now on the model can read this workspace through {} and suggest changes there. Whatever it would send waits for Y. /organize off ends that.",
                    self.organize_reader()
                ),
            ];
            self.panel("Organize", lines);
            self.status = "Organize is on. Nothing waits for Pitty there.".into();
            return;
        }
        self.open_picker(Picker::Work, "");
    }

    fn stage_task(&mut self, task: u64) {
        let Some(item) = self
            .organize_items
            .iter()
            .find(|item| item.task == Some(task))
            .cloned()
        else {
            self.show_organize();
            self.status = format!("Task {task} is not assigned to Pitty. These are:");
            return;
        };
        self.stage_item(&item);
    }

    /// Put an item into the composer, before anything already written there.
    pub(super) fn stage_item(&mut self, item: &Item) {
        let draft = self.input.value();
        self.input.set(&if draft.trim().is_empty() {
            item.prompt.clone()
        } else {
            format!("{}\n\n{draft}", item.prompt)
        });
        self.panel = None;
        self.status = format!(
            "Read it, change what you like, and press Enter to start. It goes to {}.",
            self.organize_reader()
        );
    }

    pub(super) fn organize_matches(&self) -> Vec<Item> {
        let query = self.input.value().to_lowercase();
        self.organize_items
            .iter()
            .filter(|item| {
                let number = item.task.map(|task| task.to_string()).unwrap_or_default();
                format!("{number} {} {}", item.title, item.detail)
                    .to_lowercase()
                    .contains(&query)
            })
            .cloned()
            .collect()
    }

    pub(super) fn draw_organize(
        &mut self,
        frame: &mut Frame,
        (x, y, w, h): (usize, usize, usize, usize),
        colors: &Colors,
    ) {
        let items = self.organize_matches();
        self.picker_index = self.picker_index.min(items.len().saturating_sub(1));
        let who = self.organize.as_ref().map_or(String::new(), |connection| {
            if connection.supervisor().is_empty() {
                format!(" · {}", connection.agent())
            } else {
                format!(
                    " · {}, who answers to {}",
                    connection.agent(),
                    connection.supervisor()
                )
            }
        });
        frame.text(
            x,
            y,
            &format!("ORGANIZE{who} · {} waiting", items.len()),
            colors.accent,
            w,
        );
        let note = format!(
            "This list went to no model. Once you send a message, the model reads the workspace through {}.",
            self.organize_reader()
        );
        let notes = wrap_words(&note, w);
        let top = if h >= notes.len() + 6 {
            for (row, line) in notes.iter().enumerate() {
                frame.text(x, y + 1 + row, line, colors.muted, w);
            }
            notes.len() + 2
        } else {
            2
        };
        if items.is_empty() {
            frame.text(
                x,
                y + top,
                "Nothing fits. Edit the filter.",
                colors.muted,
                w,
            );
            return;
        }
        self.picker_rows = h.saturating_sub(top).checked_div(2).unwrap_or(1).max(1);
        let start = self.picker_index.saturating_sub(self.picker_rows - 1);
        let digits = items
            .iter()
            .filter_map(|item| item.task)
            .map(|task| task.to_string().len())
            .max()
            .unwrap_or(1);
        for (row, item) in items.iter().skip(start).take(self.picker_rows).enumerate() {
            let selected = start + row == self.picker_index;
            let style = if selected {
                colors.selected
            } else {
                colors.base
            };
            let line = y + top + row * 2;
            let number = item.task.map(|task| task.to_string()).unwrap_or("-".into());
            frame.fill(x, line, w, 2, style);
            frame.text(
                x,
                line,
                &format!(
                    "{} {number:>digits$}  {}",
                    if selected { "›" } else { " " },
                    item.title
                ),
                style,
                w,
            );
            frame.text(
                x + digits + 4,
                line + 1,
                &item.detail,
                style,
                w.saturating_sub(digits + 4),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Answer, Served, serve};
    use crate::organize::tests::{KEY, my_work, opening, whats_waiting};
    use clap::Parser;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let path = env::temp_dir().join(format!(
                "pitty-organize-{}-{}",
                std::process::id(),
                history::now()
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

    fn app(served: &Served, folder: &Folder) -> App {
        let key = folder.0.join(".env");
        App::new(
            Args::try_parse_from([
                "pitty",
                "--no-history",
                "--organize-url",
                &served.base,
                "--key-file",
                key.to_str().unwrap(),
            ])
            .unwrap(),
        )
    }
    fn settle(app: &mut App) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while app.organize_opening.is_some() {
            assert!(Instant::now() < deadline);
            app.receive();
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn screen(app: &mut App, w: usize, h: usize) -> String {
        app.draw(w, h).plain_text()
    }

    #[test]
    fn a_key_is_checked_masked_saved_and_opens_the_list() {
        let folder = Folder::new();
        let served = serve(opening());
        let mut app = app(&served, &folder);
        app.organize_command("").unwrap();
        assert!(app.key_mode && app.key_for == KeyFor::Organize);
        app.input.set("sk-or-not-this-one");
        app.handle(Key::Enter);
        assert!(app.status.contains("starts with oak_"), "{}", app.status);
        assert!(served.requests().is_empty());
        app.input.set(KEY);
        assert!(!screen(&mut app, 100, 30).contains("fixture-agent"));
        app.handle(Key::Enter);
        assert!(!app.key_mode);
        settle(&mut app);
        assert!(app.args.organize && app.organize_on().is_some());
        let saved = fs::read_to_string(folder.0.join(".env")).unwrap();
        assert!(saved.contains(&format!("ORGANIZE_AGENT_KEY={KEY}")));
        // Saving it does not turn the key file into the chat key's only place.
        let shown = screen(&mut app, 100, 30);
        for expected in [
            "ORGANIZE · Pitty, who answers to Ana · 4 waiting",
            "This list went to no model.",
            "› 12  Fix the greeting",
            "To-do · due 2027-01-03",
        ] {
            assert!(shown.contains(expected), "{expected}\n{shown}");
        }
        assert!(!shown.contains(KEY));
        app.handle(Key::Enter);
        assert!(app.picker.is_none());
        let staged = app.input.value();
        assert!(staged.starts_with("Work on task 12 from Organize: “Fix the greeting”."));
        assert!(app.pending.is_none(), "nothing is sent until Enter");
        assert!(screen(&mut app, 120, 30).contains("organize"));
    }

    #[test]
    fn a_refused_key_is_not_saved() {
        let folder = Folder::new();
        let served = serve(vec![Answer::new(
            401,
            serde_json::json!({"code": "unauthorized", "message": "Send a current agent key."}),
        )]);
        let mut app = app(&served, &folder);
        app.input.set("my draft");
        app.organize_command("key").unwrap();
        app.input.set(KEY);
        app.handle(Key::Enter);
        settle(&mut app);
        assert!(app.status.contains("does not accept this agent key"));
        assert!(!folder.0.join(".env").exists());
        assert!(app.organize.is_none() && !app.args.organize);
        assert_eq!(app.input.value(), "my draft");
    }

    #[test]
    fn a_task_is_staged_by_number_and_off_takes_the_tools_away() {
        let folder = Folder::new();
        let mut answers = opening();
        answers.extend([Answer::ok(my_work()), Answer::ok(whats_waiting())]);
        let served = serve(answers);
        fs::write(folder.0.join(".env"), format!("ORGANIZE_AGENT_KEY={KEY}\n")).unwrap();
        let mut app = app(&served, &folder);
        app.input.set("Be brief.");
        app.organize_command("#15").unwrap();
        settle(&mut app);
        let staged = app.input.value();
        assert!(staged.starts_with("Work on task 15 from Organize"));
        assert!(staged.contains("It was sent back: “Please add a test.”"));
        assert!(staged.ends_with("Be brief."));
        app.input.clear();
        app.organize_command("99").unwrap();
        settle(&mut app);
        assert!(app.status.contains("Task 99 is not assigned to Pitty"));
        assert!(app.picker == Some(Picker::Work));
        // The filter finds by number or word.
        app.input.set("logo");
        assert!(app.organize_matches().is_empty());
        app.input.set("launch");
        assert_eq!(app.organize_matches().len(), 1);
        app.handle(Key::Escape);
        app.organize_command("off").unwrap();
        assert!(app.organize_on().is_none());
        assert!(app.organize_command("sideways").is_err());
        app.args.tools = crate::ToolsSetting::Off;
        assert!(app.organize_command("").unwrap_err().contains("/tools ask"));
    }
}
