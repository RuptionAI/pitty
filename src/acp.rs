//! Pitty held by another program, over the Agent Client Protocol, version 1
//! (<https://agentclientprotocol.com/protocol/v1/overview>).
//!
//! The host shows the conversation and every review; Pitty keeps its rule. In
//! Ask mode nothing is changed, run, or sent until the host answers for its
//! user, and an answer Pitty does not recognize counts as no. Conversations
//! are saved with the terminal's own, so a host can go on with one later.
use crate::{
    Args, ToolsSetting,
    chat::{self, CallInfo, CallKind, Kit, Policy, Review, ToolEvent},
    history::{self, ActionRecord, Conversation, assistant},
    interface::InterfaceKind,
    local_tools::LocalTools,
    mcp_client::{MAX_SERVERS, Servers, Settings},
    organize::Connection,
    stdio::{POLL_INTERVAL, Transport, read_frame, rpc_error, rpc_result, valid_id},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use pitty_core::{Attachment, ChatReply, ChatRequest, Message};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender},
    },
    time::{Duration, Instant},
};

const PROTOCOL: u64 = 1;
/// A host that stops reading ends the connection after this long.
const STALL_LIMIT: Duration = Duration::from_secs(20);
/// How long running work may take to stop once the connection ends.
const END_LIMIT: Duration = Duration::from_secs(5);
const MAX_SESSIONS: usize = 32;

const ONCE: &str = "allow-once";
const ALWAYS: &str = "allow-session";
const REJECT: &str = "reject-once";
const WORKING: &str = "This session is still working on a prompt.";

const INVALID_REQUEST: i32 = -32600;
const NO_METHOD: i32 = -32601;
const INVALID_PARAMS: i32 = -32602;
const INTERNAL: i32 = -32603;
const SIGN_IN: i32 = -32000;
const NOT_FOUND: i32 = -32002;

#[derive(Debug)]
struct Problem {
    code: i32,
    message: String,
    data: Option<Value>,
}
impl Problem {
    fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
    fn unknown_session(id: &str) -> Self {
        Self {
            data: Some(json!({"sessionId": id})),
            ..Self::new(NOT_FOUND, "There is no such session here.")
        }
    }
    fn reply(self, id: Value) -> Value {
        let mut reply = rpc_error(id, self.code, &self.message);
        if let Some(data) = self.data {
            reply["error"]["data"] = data;
        }
        reply
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    New,
    Load,
    Resume,
    Fork,
}

/// A session whose servers have started.
struct Opened {
    how: How,
    chat: Conversation,
    kit: Kit,
    problems: Vec<String>,
}

enum Event {
    Frame(io::Result<Option<Vec<u8>>>),
    Opened {
        id: Value,
        result: Box<Result<Opened, Problem>>,
    },
    Tool {
        session: String,
        turn: u64,
        event: ToolEvent,
    },
    Finished {
        session: String,
        turn: u64,
        result: Result<ChatReply, String>,
    },
}

/// A review the host has not answered yet.
struct Asked {
    session: String,
    response: Sender<bool>,
}

struct Turn {
    number: u64,
    /// The `session/prompt` request this answers.
    request: Value,
    cancel: Arc<AtomicBool>,
    /// Unique in the conversation, also after Pitty has been restarted.
    label: usize,
    said: u64,
    /// Text already emitted via `agent_message_chunk` during SSE streaming.
    streamed: String,
    /// Calls the host knows, with the content that stays on them.
    calls: HashMap<u64, (CallKind, Vec<Value>)>,
    actions: Vec<ActionRecord>,
    /// A `session/close` to answer once this has stopped.
    closing: Option<Value>,
}

struct Session {
    chat: Conversation,
    kit: Kit,
    policy: Policy,
    turn: Option<Turn>,
}

struct Agent {
    args: Args,
    /// Where conversations are kept; `None` keeps them in memory.
    history: Option<PathBuf>,
    organize: Option<Arc<Connection>>,
    events: SyncSender<Event>,
    /// Messages for the host, in order.
    out: Vec<Value>,
    ready: bool,
    sessions: HashMap<String, Session>,
    opening: usize,
    asked: HashMap<u64, Asked>,
    next_request: u64,
    next_turn: u64,
}

pub fn run(args: Args) -> Result<(), String> {
    if args.needs_explicit_model() {
        return Err(format!(
            "The {} interface needs --model with --acp.",
            args.interface.label()
        ));
    }
    let stdout = Transport::stdout("ACP", STALL_LIMIT)?;
    let _handlers = crate::signals::install(&[libc::SIGINT, libc::SIGTERM, libc::SIGHUP])?;
    let history = if args.no_history {
        None
    } else {
        history::dir()
    };
    let (events, received) = mpsc::sync_channel(256);
    serve(
        Agent::new(args, history, events),
        received,
        io::stdin(),
        stdout,
        || crate::signals::received().is_some(),
    )
}

/// Serve one host until its input ends, it stops reading, or a signal arrives.
/// Work that still runs then is stopped first, and its last replies delivered.
fn serve(
    mut agent: Agent,
    received: Receiver<Event>,
    input: impl Read + Send + 'static,
    mut output: Transport,
    stopped: impl Fn() -> bool,
) -> Result<(), String> {
    let frames = agent.events.clone();
    std::thread::Builder::new()
        .name("pitty-acp-input".into())
        .spawn(move || {
            let mut input = BufReader::new(input);
            loop {
                let next = read_frame(&mut input);
                let stop = !matches!(&next, Ok(Some(_)));
                if frames.send(Event::Frame(next)).is_err() || stop {
                    return;
                }
            }
        })
        .map_err(|e| format!("Cannot read ACP input: {e}"))?;
    let mut result = Ok(());
    let mut ending: Option<Instant> = None;
    loop {
        if ending.is_none() && (stopped() || output.disconnected()) {
            ending = Some(Instant::now());
            agent.cancel_all();
        }
        if ending.is_some_and(|since| agent.idle() || since.elapsed() > END_LIMIT) {
            return result;
        }
        match received.recv_timeout(POLL_INTERVAL) {
            Ok(Event::Frame(Ok(Some(frame)))) => {
                if ending.is_none() {
                    agent.frame(&frame);
                }
            }
            Ok(Event::Frame(end)) => {
                if let Err(error) = end {
                    agent
                        .out
                        .push(rpc_error(Value::Null, INVALID_REQUEST, &error.to_string()));
                    result = Err(format!("ACP input closed: {error}"));
                }
                ending.get_or_insert_with(Instant::now);
                agent.cancel_all();
            }
            Ok(event) => agent.event(event),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return result,
        }
        for message in std::mem::take(&mut agent.out) {
            if let Err(error) = output.send(&message, || false) {
                if !output.vanished() && ending.is_none() {
                    result = Err(error);
                }
                ending.get_or_insert_with(Instant::now);
                agent.cancel_all();
                break;
            }
        }
    }
}

/// An absolute folder path from the host.
fn folder(value: &Value) -> Result<PathBuf, Problem> {
    value
        .as_str()
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| Problem::new(INVALID_PARAMS, "cwd must be an absolute path."))
}

/// What a link in a prompt points to: a path for a file, else the address.
fn target(uri: &str) -> String {
    reqwest::Url::parse(uri)
        .ok()
        .filter(|url| url.scheme() == "file")
        .and_then(|url| url.to_file_path().ok())
        .map(|path| path.display().to_string())
        .unwrap_or_else(|| uri.to_string())
}

/// A prompt as Pitty sends it: its text, with links where they stood, and its
/// embedded files and images as attachments.
fn message(prompt: &Value) -> Result<Message, Problem> {
    let invalid = |why: &str| Problem::new(INVALID_PARAMS, why);
    let blocks = prompt
        .as_array()
        .ok_or_else(|| invalid("prompt must be a list of content blocks."))?;
    let mut text = String::new();
    let mut files = Vec::new();
    for block in blocks {
        match block["type"].as_str() {
            Some("text") => text.push_str(
                block["text"]
                    .as_str()
                    .ok_or_else(|| invalid("A text block needs text."))?,
            ),
            Some("resource_link") => text.push_str(&target(
                block["uri"]
                    .as_str()
                    .ok_or_else(|| invalid("A resource link needs a uri."))?,
            )),
            Some("resource") => {
                let resource = &block["resource"];
                let (Some(uri), Some(content)) =
                    (resource["uri"].as_str(), resource["text"].as_str())
                else {
                    return Err(invalid("Pitty takes embedded text here, not binary files."));
                };
                let name = target(uri);
                text.push_str(&name);
                files.push(Attachment {
                    name,
                    kind: "text".into(),
                    mime: "text/plain".into(),
                    data: content.to_string(),
                });
            }
            Some("image") => {
                let mime = block["mimeType"].as_str().unwrap_or_default();
                let data = block["data"].as_str().unwrap_or_default();
                if !matches!(
                    mime,
                    "image/png" | "image/jpeg" | "image/gif" | "image/webp"
                ) {
                    return Err(invalid("Images must be PNG, JPEG, GIF, or WebP."));
                }
                let bytes = STANDARD
                    .decode(data)
                    .map_err(|_| invalid("The image is not valid base64."))?;
                if bytes.is_empty() || bytes.len() as u64 > crate::attachments::FILE_LIMIT {
                    return Err(invalid("An image must be between 1 byte and 16 MiB."));
                }
                files.push(Attachment {
                    name: "image".into(),
                    kind: "image".into(),
                    mime: mime.into(),
                    data: data.to_string(),
                });
            }
            _ => {
                return Err(invalid(
                    "Pitty takes text, links, embedded text, and images here.",
                ));
            }
        }
    }
    if text.trim().is_empty() {
        if files.is_empty() {
            return Err(invalid("The prompt is empty."));
        }
        text = "Please describe the attached files.".into();
    }
    let mut message = Message::user(text);
    message.attachments = files;
    Ok(message)
}

fn kind(kind: CallKind) -> &'static str {
    match kind {
        CallKind::Read => "read",
        CallKind::Search => "search",
        CallKind::Edit => "edit",
        CallKind::Execute => "execute",
        CallKind::Fetch => "fetch",
        CallKind::Other => "other",
    }
}

fn text(text: &str) -> Value {
    json!({"type": "content", "content": {"type": "text", "text": text}})
}

/// Text a host must show as it is: hosts read message text as Markdown.
fn verbatim(content: &str) -> Value {
    let longest = content
        .split(|c| c != '`')
        .map(str::len)
        .max()
        .unwrap_or_default();
    let fence = "`".repeat(longest.max(2) + 1);
    text(&format!("{fence}\n{}\n{fence}", content.trim_end()))
}

fn mode_name(auto: bool) -> &'static str {
    if auto { "auto" } else { "ask" }
}
const MODES: [(&str, &str, &str); 2] = [
    (
        "ask",
        "Ask",
        "Every change, command, web request, and message to Organize waits for your answer.",
    ),
    (
        "auto",
        "Auto",
        "Actions run without a review until you switch back. Each one is still logged.",
    ),
];

/// The session's mode, in the current form and in the one older hosts read.
fn settings(auto: bool, tools: bool) -> Value {
    if !tools {
        return json!({"configOptions": []});
    }
    let current = mode_name(auto);
    let options: Vec<Value> = MODES
        .iter()
        .map(|(id, name, what)| json!({"value": id, "name": name, "description": what}))
        .collect();
    let modes: Vec<Value> = MODES
        .iter()
        .map(|(id, name, what)| json!({"id": id, "name": name, "description": what}))
        .collect();
    json!({
        "configOptions": [{
            "id": "mode", "name": "Review", "category": "mode", "type": "select",
            "description": "Whether actions wait for your answer.",
            "currentValue": current, "options": options,
        }],
        "modes": {"currentModeId": current, "availableModes": modes},
    })
}

impl Agent {
    fn new(args: Args, history: Option<PathBuf>, events: SyncSender<Event>) -> Self {
        Self {
            args,
            history,
            organize: None,
            events,
            out: Vec::new(),
            ready: false,
            sessions: HashMap::new(),
            opening: 0,
            asked: HashMap::new(),
            next_request: 0,
            next_turn: 1,
        }
    }

    /// Nothing runs and nothing is starting.
    fn idle(&self) -> bool {
        self.opening == 0 && self.sessions.values().all(|session| session.turn.is_none())
    }

    fn update(&mut self, session: &str, update: Value) {
        self.out.push(json!({
            "jsonrpc": "2.0", "method": "session/update",
            "params": {"sessionId": session, "update": update},
        }));
    }

    fn frame(&mut self, frame: &[u8]) {
        if frame.iter().all(u8::is_ascii_whitespace) {
            return;
        }
        match serde_json::from_slice::<Value>(frame) {
            Ok(message) => self.handle(&message),
            Err(_) => self
                .out
                .push(rpc_error(Value::Null, -32700, "Invalid JSON.")),
        }
    }

    fn handle(&mut self, message: &Value) {
        let refuse = |code, why: &str| rpc_error(Value::Null, code, why);
        let Some(object) = message.as_object() else {
            self.out
                .push(refuse(INVALID_REQUEST, "Send one JSON-RPC message a line."));
            return;
        };
        let id = object.get("id").cloned();
        if message["jsonrpc"] != "2.0"
            || id.as_ref().is_some_and(|id| !id.is_null() && !valid_id(id))
        {
            self.out
                .push(refuse(INVALID_REQUEST, "Expected a JSON-RPC 2.0 message."));
            return;
        }
        let Some(method) = message["method"].as_str() else {
            if object.contains_key("result") || object.contains_key("error") {
                self.answered(message);
            } else {
                let id = id.unwrap_or(Value::Null);
                self.out
                    .push(rpc_error(id, INVALID_REQUEST, "The method is missing."));
            }
            return;
        };
        let params = object.get("params").cloned().unwrap_or_else(|| json!({}));
        let Some(id) = id else {
            self.notified(method, &params);
            return;
        };
        let reply = if params.is_object() {
            self.request(&id, method, &params)
        } else {
            Err(Problem::new(INVALID_PARAMS, "params must be an object."))
        };
        match reply {
            Ok(Some(result)) => self.out.push(rpc_result(id, result)),
            // Answered once the work behind it is done.
            Ok(None) => {}
            Err(problem) => self.out.push(problem.reply(id)),
        }
    }

    fn notified(&mut self, method: &str, params: &Value) {
        match method {
            "session/cancel" => {
                if let Some(session) = params["sessionId"].as_str() {
                    self.cancel(session);
                }
            }
            // A running prompt can also be canceled as a request.
            "$/cancel_request" => {
                let running = self.sessions.iter().find_map(|(id, session)| {
                    let turn = session.turn.as_ref()?;
                    (turn.request == params["requestId"]).then(|| id.clone())
                });
                if let Some(session) = running {
                    self.cancel(&session);
                }
            }
            _ => {}
        }
    }

    fn request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Result<Option<Value>, Problem> {
        match method {
            "initialize" => {
                self.ready = true;
                Ok(Some(self.hello(params)))
            }
            _ if !self.ready => Err(Problem::new(
                INVALID_REQUEST,
                "Call initialize before anything else.",
            )),
            "authenticate" => match params["methodId"].as_str() {
                Some("pitty-key") => self.signed_in().map(|()| Some(json!({}))),
                _ => Err(Problem::new(INVALID_PARAMS, "Pitty has no such sign-in.")),
            },
            "session/new" => self.open(id, params, How::New),
            "session/load" if self.history.is_some() => self.open(id, params, How::Load),
            "session/resume" => self.open(id, params, How::Resume),
            "session/fork" => self.open(id, params, How::Fork),
            "session/close" => Ok(self.close(id, params)),
            "session/prompt" => self.prompt(id, params).map(|()| None),
            "session/set_mode" => {
                let session = self.named(params)?;
                self.choose(&session, &params["modeId"])?;
                Ok(Some(json!({})))
            }
            "session/set_config_option" => {
                let session = self.named(params)?;
                if params["configId"] != "mode" {
                    return Err(Problem::new(INVALID_PARAMS, "Pitty has no such option."));
                }
                self.choose(&session, &params["value"])?;
                let settings = self.settings(&session);
                Ok(Some(json!({"configOptions": settings["configOptions"]})))
            }
            _ => Err(Problem::new(NO_METHOD, "Pitty does not offer this method.")),
        }
    }

    fn hello(&self, params: &Value) -> Value {
        let saved = self.history.is_some();
        let mut sessions = json!({"close": {}, "fork": {}, "additionalDirectories": {}});
        if saved {
            sessions["resume"] = json!({});
        }
        let mut methods = Vec::new();
        // A compatible endpoint works without a key, so there is no sign-in.
        if self.args.interface != InterfaceKind::Compatible {
            if params["clientCapabilities"]["auth"]["terminal"] == true {
                methods.push(json!({
                    "id": "pitty-login", "name": "Add a key", "type": "terminal", "args": ["--login"],
                    "description": "Paste your API key into Pitty's masked field. It is saved on this computer.",
                }));
            }
            methods.push(json!({
                "id": "pitty-key", "name": "Use the key saved in Pitty",
                "description": "Run pitty --login in a terminal to save one, then continue here.",
            }));
        }
        json!({
            "protocolVersion": PROTOCOL,
            "agentCapabilities": {
                "loadSession": saved,
                "promptCapabilities": {"image": true, "audio": false, "embeddedContext": true},
                "mcpCapabilities": {"http": false, "sse": false},
                "sessionCapabilities": sessions,
            },
            "agentInfo": {"name": "pitty", "title": "Pitty", "version": env!("CARGO_PKG_VERSION")},
            "authMethods": methods,
        })
    }

    fn signed_in(&self) -> Result<(), Problem> {
        crate::load_key(&self.args)
            .map(|_| ())
            .map_err(|error| Problem::new(SIGN_IN, error))
    }

    /// The session a request names, when it is open here.
    fn named(&self, params: &Value) -> Result<String, Problem> {
        let id = params["sessionId"]
            .as_str()
            .ok_or_else(|| Problem::new(INVALID_PARAMS, "sessionId is missing."))?;
        if self.sessions.contains_key(id) {
            Ok(id.to_string())
        } else {
            Err(Problem::unknown_session(id))
        }
    }

    /// The conversation a request goes on with or copies: open here, or saved.
    fn earlier(&self, params: &Value) -> Result<Conversation, Problem> {
        let id = params["sessionId"]
            .as_str()
            .ok_or_else(|| Problem::new(INVALID_PARAMS, "sessionId is missing."))?;
        if let Some(session) = self.sessions.get(id) {
            if session.turn.is_some() {
                return Err(Problem::new(INVALID_REQUEST, WORKING));
            }
            return Ok(session.chat.clone());
        }
        self.history
            .as_deref()
            .and_then(|dir| history::find(dir, id))
            .ok_or_else(|| Problem::unknown_session(id))
    }

    fn fresh(&self) -> Conversation {
        loop {
            let chat = Conversation::new(&self.args.model);
            if !self.sessions.contains_key(&chat.id) {
                return chat;
            }
        }
    }

    fn open(&mut self, id: &Value, params: &Value, how: How) -> Result<Option<Value>, Problem> {
        if self.sessions.len() + self.opening >= MAX_SESSIONS {
            return Err(Problem::new(
                INTERNAL,
                "Pitty holds at most 32 sessions at once. Close one first.",
            ));
        }
        self.signed_in()?;
        let cwd = folder(&params["cwd"])?;
        let mut roots = vec![cwd.clone()];
        for more in params["additionalDirectories"]
            .as_array()
            .into_iter()
            .flatten()
        {
            roots.push(folder(more)?);
        }
        let invalid = |error: String| Problem::new(INVALID_PARAMS, error);
        let local = LocalTools::new(roots).map_err(invalid)?;
        let servers = params["mcpServers"]
            .as_array()
            .into_iter()
            .flatten()
            .map(Settings::parse)
            .collect::<Result<Vec<_>, _>>()
            .map_err(invalid)?;
        if servers.len() > MAX_SERVERS {
            return Err(Problem::new(
                INVALID_PARAMS,
                "Pitty takes at most 16 MCP servers a session.",
            ));
        }
        let mut chat = match how {
            How::New => self.fresh(),
            How::Load | How::Resume => self.earlier(params)?,
            How::Fork => {
                let mut copy = self.earlier(params)?;
                copy.id = self.fresh().id;
                copy
            }
        };
        chat.model = self.args.model.clone();
        let mut kit: Kit = local.into();
        kit.reviewer = "acp";
        kit.organize = self.organize.clone();
        let connect = self.args.organize && kit.organize.is_none();
        if servers.is_empty() && !connect {
            self.opened(
                id.clone(),
                Opened {
                    how,
                    chat,
                    kit,
                    problems: Vec::new(),
                },
            );
            return Ok(None);
        }
        // Starting servers and reaching Organize take time; other sessions go on.
        self.opening += 1;
        let (events, args, id) = (self.events.clone(), self.args.clone(), id.clone());
        std::thread::spawn(move || {
            let go = Arc::new(AtomicBool::new(false));
            let result = (|| {
                if connect {
                    let (connection, _) = crate::organize_connection(&args, &go)
                        .map_err(|error| Problem::new(INTERNAL, error))?;
                    kit.organize = Some(Arc::new(connection));
                }
                let (servers, problems) = Servers::start(&servers, &cwd, &go);
                kit.servers = Arc::new(servers);
                Ok(Opened {
                    how,
                    chat,
                    kit,
                    problems,
                })
            })();
            let _ = events.send(Event::Opened {
                id,
                result: Box::new(result),
            });
        });
        Ok(None)
    }

    fn opened(&mut self, id: Value, opened: Opened) {
        let Opened {
            how,
            chat,
            kit,
            problems,
        } = opened;
        // The host reads Pitty's standard error as its log.
        for problem in problems {
            eprintln!("pitty: {}", pitty_ui::sanitize(&problem));
        }
        if self.organize.is_none() {
            self.organize = kit.organize.clone();
        }
        let session = chat.id.clone();
        // The host may have sent the open copy a prompt while servers started.
        if self
            .sessions
            .get(&session)
            .is_some_and(|session| session.turn.is_some())
        {
            let busy = Problem::new(INVALID_REQUEST, WORKING);
            self.out.push(busy.reply(id));
            return;
        }
        if how == How::Load {
            self.replay(&session, &chat.messages);
        }
        self.sessions.insert(
            session.clone(),
            Session {
                chat,
                kit,
                policy: Policy::new(self.args.tools == ToolsSetting::Auto),
                turn: None,
            },
        );
        let mut result = self.settings(&session);
        if matches!(how, How::New | How::Fork) {
            result["sessionId"] = json!(session);
        }
        self.out.push(rpc_result(id, result));
    }

    /// Tell the host what was said and done before, in order.
    fn replay(&mut self, session: &str, messages: &[Message]) {
        for (index, message) in messages.iter().enumerate() {
            let chunk = |text: &str, part: usize| {
                let kind = if message.role == "user" {
                    "user_message_chunk"
                } else {
                    "agent_message_chunk"
                };
                json!({"sessionUpdate": kind, "messageId": format!("msg-{index}-{part}"),
                    "content": {"type": "text", "text": text}})
            };
            let rows = message.tool_trace.as_ref().and_then(Value::as_array);
            for (part, row) in rows.into_iter().flatten().enumerate() {
                let shown = |id: &Value| format!("past-{index}-{}", id.as_str().unwrap_or("call"));
                if row["role"] == "tool" {
                    let content = verbatim(row["content"].as_str().unwrap_or_default());
                    self.update(
                        session,
                        json!({"sessionUpdate": "tool_call_update", "toolCallId": shown(&row["tool_call_id"]),
                            "status": "completed", "content": [content]}),
                    );
                    continue;
                }
                if let Some(text) = row["content"]
                    .as_str()
                    .filter(|text| !text.trim().is_empty())
                {
                    self.update(session, chunk(text, part + 1));
                }
                for call in row["tool_calls"].as_array().into_iter().flatten() {
                    let name = call["function"]["name"].as_str().unwrap_or("tool");
                    let input = call["function"]["arguments"].as_str().unwrap_or("{}");
                    self.update(
                        session,
                        json!({"sessionUpdate": "tool_call", "toolCallId": shown(&call["id"]),
                            "title": name.replace('_', " "), "name": name, "status": "pending",
                            "rawInput": serde_json::from_str::<Value>(input).unwrap_or(Value::Null)}),
                    );
                }
            }
            self.update(session, chunk(&message.content, 0));
        }
    }

    fn settings(&self, session: &str) -> Value {
        let auto = self
            .sessions
            .get(session)
            .is_some_and(|session| session.policy.auto());
        settings(auto, self.args.tools != ToolsSetting::Off)
    }

    /// The host's user chose Ask or Auto.
    fn choose(&mut self, session: &str, mode: &Value) -> Result<(), Problem> {
        let auto = match mode.as_str() {
            Some("ask") => false,
            Some("auto") => true,
            _ => return Err(Problem::new(INVALID_PARAMS, "The mode is ask or auto.")),
        };
        if self.args.tools == ToolsSetting::Off {
            return Err(Problem::new(INVALID_PARAMS, "Pitty runs without tools."));
        }
        if let Some(session) = self.sessions.get(session) {
            session.policy.set_auto(auto);
        }
        Ok(())
    }

    fn close(&mut self, id: &Value, params: &Value) -> Option<Value> {
        let session = params["sessionId"].as_str().unwrap_or_default().to_string();
        self.cancel(&session);
        if let Some(turn) = self
            .sessions
            .get_mut(&session)
            .and_then(|session| session.turn.as_mut())
        {
            // Its prompt is answered first, then this.
            turn.closing = Some(id.clone());
            return None;
        }
        self.sessions.remove(&session);
        Some(json!({}))
    }

    fn cancel(&mut self, session: &str) {
        if let Some(turn) = self
            .sessions
            .get(session)
            .and_then(|session| session.turn.as_ref())
        {
            crate::http::cancel(&turn.cancel);
        }
        self.asked.retain(|_, asked| {
            if asked.session == session {
                let _ = asked.response.send(false);
            }
            asked.session != session
        });
    }

    fn cancel_all(&mut self) {
        let all: Vec<String> = self.sessions.keys().cloned().collect();
        for session in all {
            self.cancel(&session);
        }
    }

    fn prompt(&mut self, id: &Value, params: &Value) -> Result<(), Problem> {
        let name = self.named(params)?;
        let message = message(&params["prompt"])?;
        let number = self.next_turn;
        let events = self.events.clone();
        let args = self.args.clone();
        let limit =
            crate::attachments::chat_limit().map_err(|error| Problem::new(INTERNAL, error))?;
        let Some(session) = self.sessions.get_mut(&name) else {
            return Err(Problem::unknown_session(&name));
        };
        if session.turn.is_some() {
            return Err(Problem::new(INVALID_REQUEST, WORKING));
        }
        let mut messages = session.chat.messages.clone();
        messages.push(message.clone());
        let payload = ChatRequest { messages };
        payload.validate().map_err(|error| {
            Problem::new(INVALID_REQUEST, format!("{error} Start a new session."))
        })?;
        if serde_json::to_vec(&payload).map_or(true, |bytes| bytes.len() > limit) {
            return Err(Problem::new(
                INVALID_REQUEST,
                "This conversation is too large to go on. Start a new session.",
            ));
        }
        if session.chat.messages.is_empty() && session.chat.title == "New chat" {
            session.chat.title = pitty_ui::sanitize(&message.content)
                .replace('\n', " ")
                .chars()
                .take(60)
                .collect();
        }
        session.chat.messages.push(message);
        let cancel = Arc::new(AtomicBool::new(false));
        session.turn = Some(Turn {
            number,
            request: id.clone(),
            cancel: cancel.clone(),
            label: session.chat.messages.len(),
            said: 0,
            streamed: String::new(),
            calls: HashMap::new(),
            actions: Vec::new(),
            closing: None,
        });
        self.next_turn += 1;
        let (kit, policy) = (session.kit.clone(), session.policy.clone());
        std::thread::spawn(move || {
            let (sender, tools) = mpsc::channel();
            let worker = std::thread::spawn(move || {
                if args.tools == ToolsSetting::Off {
                    chat::request(&args, &payload, cancel)
                } else {
                    chat::request_with_tools(&args, &payload, cancel, kit, sender, policy)
                }
            });
            // Every event goes out before the result that ends the turn.
            for event in tools {
                let event = Event::Tool {
                    session: name.clone(),
                    turn: number,
                    event,
                };
                if events.send(event).is_err() {
                    break;
                }
            }
            let result = worker
                .join()
                .unwrap_or_else(|_| Err("The request stopped unexpectedly.".into()));
            let _ = events.send(Event::Finished {
                session: name,
                turn: number,
                result,
            });
        });
        Ok(())
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Frame(_) => {}
            Event::Opened { id, result } => {
                self.opening = self.opening.saturating_sub(1);
                match *result {
                    Ok(opened) => self.opened(id, opened),
                    Err(problem) => self.out.push(problem.reply(id)),
                }
            }
            Event::Tool {
                session,
                turn,
                event,
            } => self.tool(&session, turn, event),
            Event::Finished {
                session,
                turn,
                result,
            } => self.finished(&session, turn, result),
        }
    }

    fn turn(&mut self, session: &str, number: u64) -> Option<&mut Turn> {
        self.sessions
            .get_mut(session)?
            .turn
            .as_mut()
            .filter(|turn| turn.number == number)
    }

    fn tool(&mut self, session: &str, number: u64, event: ToolEvent) {
        let Some(turn) = self.turn(session, number) else {
            if let ToolEvent::Approval { response, .. } = event {
                let _ = response.send(false);
            }
            return;
        };
        let label = turn.label;
        let shown = |id: u64| format!("call-{label}-{id}");
        match event {
            ToolEvent::Progress(_) => {}
            ToolEvent::Delta(piece) => {
                if !piece.is_empty() && !turn.cancel.load(Ordering::SeqCst) {
                    let clean = pitty_ui::sanitize(&piece);
                    if !clean.is_empty() {
                        turn.streamed.push_str(&clean);
                        let id = format!("msg-{label}-stream-{}", turn.said);
                        self.update(
                            session,
                            json!({"sessionUpdate": "agent_message_chunk", "messageId": id,
                                "content": {"type": "text", "text": clean}}),
                        );
                    }
                }
            }
            ToolEvent::DeltaReset => {
                if !turn.streamed.is_empty() {
                    turn.streamed.clear();
                    turn.said += 1;
                }
            }
            ToolEvent::Said(words) => {
                if turn.streamed.is_empty() {
                    turn.said += 1;
                    let id = format!("msg-{label}-{}", turn.said);
                    self.update(
                        session,
                        json!({"sessionUpdate": "agent_message_chunk", "messageId": id,
                            "content": {"type": "text", "text": words}}),
                    );
                }
            }
            ToolEvent::Started(call) => {
                let mut update = described(&call, &shown(call.id));
                update["sessionUpdate"] = json!("tool_call");
                update["status"] = json!("pending");
                let content = difference(&call);
                if !content.is_empty() {
                    update["content"] = json!(content);
                }
                turn.calls.insert(call.id, (call.kind, content));
                self.update(session, update);
            }
            ToolEvent::Approval {
                call,
                summary,
                detail,
                review,
                response,
            } => {
                if turn.cancel.load(Ordering::SeqCst) {
                    let _ = response.send(false);
                    return;
                }
                let id = self.next_request;
                self.next_request += 1;
                let subject = match &call {
                    Some(call) => {
                        let mut subject = described(call, &shown(call.id));
                        subject["status"] = json!("pending");
                        // An edit is shown as its difference. Everything else
                        // shows the words the terminal's review shows.
                        let mut content = difference(call);
                        if content.is_empty() {
                            content.push(verbatim(&detail));
                        }
                        subject["content"] = json!(content);
                        subject
                    }
                    None => json!({
                        "toolCallId": format!("check-in-{label}-{id}"), "title": summary,
                        "kind": "other", "status": "pending", "content": [text(&detail)],
                    }),
                };
                let (once, always, reject) = match review {
                    Review::Action => (
                        "Run once",
                        "Run this, and everything else in this session without asking",
                        "Decline",
                    ),
                    Review::Continue => (
                        "Continue",
                        "Continue, and run everything else in this session without asking",
                        "Stop here",
                    ),
                };
                self.asked.insert(
                    id,
                    Asked {
                        session: session.to_string(),
                        response,
                    },
                );
                self.out.push(json!({
                    "jsonrpc": "2.0", "id": id, "method": "session/request_permission",
                    "params": {"sessionId": session, "toolCall": subject, "options": [
                        {"optionId": ONCE, "name": once, "kind": "allow_once"},
                        {"optionId": ALWAYS, "name": always, "kind": "allow_always"},
                        {"optionId": REJECT, "name": reject, "kind": "reject_once"},
                    ]},
                }));
            }
            ToolEvent::Running(id) => self.update(
                session,
                json!({"sessionUpdate": "tool_call_update", "toolCallId": shown(id), "status": "in_progress"}),
            ),
            ToolEvent::Completed {
                id,
                summary,
                output,
                failed,
            } => {
                let summary = pitty_ui::sanitize(&summary);
                let output = pitty_ui::sanitize(&output);
                let record = ActionRecord::new("Pitty".into(), &summary, &output);
                turn.actions.push(record.clone());
                let mut update = json!({
                    "toolCallId": shown(id),
                    "status": if failed { "failed" } else { "completed" },
                });
                match turn.calls.remove(&id) {
                    Some((kind, mut content)) => {
                        content.push(match kind {
                            CallKind::Read | CallKind::Search | CallKind::Execute => {
                                verbatim(&output)
                            }
                            _ => text(&output),
                        });
                        update["sessionUpdate"] = json!("tool_call_update");
                        update["content"] = json!(content);
                    }
                    // It failed its checks, so the host has not heard of it.
                    None => {
                        update["sessionUpdate"] = json!("tool_call");
                        update["title"] = json!(summary);
                        update["content"] = json!([text(&output)]);
                    }
                }
                self.update(session, update);
                if let Some(session) = self.sessions.get_mut(session) {
                    session.chat.record(record);
                }
                self.save(session);
            }
        }
    }

    /// The host's answer to a review. Only the two choices that say yes do.
    fn answered(&mut self, message: &Value) {
        let Some(asked) = message["id"].as_u64().and_then(|id| self.asked.remove(&id)) else {
            return;
        };
        let outcome = &message["result"]["outcome"];
        let verdict = crate::tool_policy_cert::classify_acp_reply(
            outcome["outcome"] == "selected",
            outcome["optionId"].as_str(),
        );
        if verdict == crate::tool_policy_cert::AcpVerdict::AllowSession {
            if let Some(session) = self.sessions.get(&asked.session) {
                session.policy.set_auto(true);
            }
            let settings = self.settings(&asked.session);
            self.update(
                &asked.session,
                json!({"sessionUpdate": "config_option_update", "configOptions": settings["configOptions"]}),
            );
            self.update(
                &asked.session,
                json!({"sessionUpdate": "current_mode_update", "currentModeId": "auto"}),
            );
        }
        let _ = asked
            .response
            .send(verdict != crate::tool_policy_cert::AcpVerdict::Deny);
    }

    fn finished(&mut self, name: &str, number: u64, result: Result<ChatReply, String>) {
        if self.turn(name, number).is_none() {
            return;
        }
        let Some(session) = self.sessions.get_mut(name) else {
            return;
        };
        let Some(turn) = session.turn.take() else {
            return;
        };
        let canceled = turn.cancel.load(Ordering::SeqCst);
        session.chat.updated = history::now();
        let mut said = None;
        let reply = match result {
            Ok(reply) => {
                let stop = if canceled {
                    "cancelled"
                } else if reply.truncated {
                    "max_tokens"
                } else if reply.turn_limit {
                    "max_turn_requests"
                } else {
                    "end_turn"
                };
                said = Some(reply.message.content.clone());
                session.chat.messages.push(reply.message);
                rpc_result(turn.request, json!({"stopReason": stop}))
            }
            Err(error) => {
                // What did run stays in the conversation, so the next prompt
                // knows about it. A turn that did nothing leaves no trace.
                if canceled || !turn.actions.is_empty() {
                    let mut note = if canceled {
                        "The user stopped this before it was finished.".to_string()
                    } else {
                        pitty_ui::sanitize(&error)
                    };
                    for action in &turn.actions {
                        note.push_str(&format!("\n\n{}\n{}", action.summary, action.output));
                    }
                    session.chat.messages.push(assistant(note));
                } else {
                    session.chat.messages.pop();
                }
                if canceled {
                    rpc_result(turn.request, json!({"stopReason": "cancelled"}))
                } else {
                    rpc_error(turn.request, INTERNAL, &pitty_ui::sanitize(&error))
                }
            }
        };
        if let Some(words) = said {
            let unsent = if turn.streamed.is_empty() {
                Some(words.as_str())
            } else if let Some(rest) = words.strip_prefix(&turn.streamed) {
                (!rest.is_empty()).then_some(rest)
            } else {
                Some(words.as_str())
            };
            if let Some(text) = unsent {
                let msg_id = if turn.streamed.is_empty() {
                    format!("msg-{}-0", turn.label)
                } else {
                    format!("msg-{}-stream-{}", turn.label, turn.said)
                };
                self.update(
                    name,
                    json!({"sessionUpdate": "agent_message_chunk", "messageId": msg_id,
                        "content": {"type": "text", "text": text}}),
                );
            }
        }
        self.save(name);
        self.out.push(reply);
        if let Some(close) = turn.closing {
            self.sessions.remove(name);
            self.out.push(rpc_result(close, json!({})));
        }
    }

    fn save(&self, name: &str) {
        if let (Some(dir), Some(session)) = (&self.history, self.sessions.get(name))
            && !session.chat.messages.is_empty()
            && let Err(error) = history::save(dir, &session.chat)
        {
            eprintln!("pitty: Could not save the conversation: {error}");
        }
    }
}

/// What a host needs to show a call.
fn described(call: &CallInfo, id: &str) -> Value {
    let mut shown = json!({
        "toolCallId": id, "title": call.title, "name": call.tool,
        "kind": kind(call.kind), "rawInput": call.input,
    });
    if let Some(path) = &call.path {
        shown["locations"] = json!([{"path": path.display().to_string()}]);
    }
    shown
}

/// An edit as a file before and after it.
fn difference(call: &CallInfo) -> Vec<Value> {
    call.change
        .iter()
        .map(|change| {
            json!({"type": "diff", "path": Path::display(&change.path).to_string(),
                "oldText": change.old, "newText": change.new})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixture::{Answer, Served, serve as fixture};
    use clap::Parser;
    use std::fs;

    struct Folder(PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "pitty-acp-{name}-{}-{}",
                std::process::id(),
                history::now()
            ));
            fs::create_dir_all(path.join("work")).unwrap();
            // The path as the tools print it.
            Self(fs::canonicalize(path).unwrap())
        }
        fn work(&self) -> PathBuf {
            self.0.join("work")
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn says(text: &str) -> Answer {
        Answer::ok(
            json!({"choices": [{"message": {"role": "assistant", "content": text}, "finish_reason": "stop"}]}),
        )
    }
    fn calls(name: &str, arguments: Value) -> Answer {
        Answer::ok(
            json!({"choices": [{"message": {"role": "assistant", "content": "On it.",
            "tool_calls": [{"id": "call_1", "type": "function", "function": {"name": name, "arguments": arguments.to_string()}}]},
            "finish_reason": "tool_calls"}]}),
        )
    }
    fn writes(name: &str) -> Answer {
        calls("write_file", json!({"path": name, "content": "Hello.\n"}))
    }

    /// A host in the same process: it sends, and reads what comes back.
    struct Host {
        agent: Agent,
        received: Receiver<Event>,
        next: u64,
        seen: Vec<Value>,
    }
    impl Host {
        fn new(served: &Served, folder: &Folder, more: &[&str]) -> Self {
            let base = format!("{}/v1", served.base);
            let key = folder.0.join("no-key");
            let mut words = vec![
                "pitty",
                "--acp",
                "--interface",
                "compatible",
                "--base-url",
                &base,
                "--model",
                "fixture/model",
                "--key-file",
                key.to_str().unwrap(),
            ];
            words.extend(more);
            let args = Args::try_parse_from(words).unwrap();
            let (events, received) = mpsc::sync_channel(256);
            let history = (!args.no_history).then(|| folder.0.join("chats"));
            Self {
                agent: Agent::new(args, history, events),
                received,
                next: 100,
                seen: Vec::new(),
            }
        }
        fn send(&mut self, method: &str, params: Value) -> Value {
            self.next += 1;
            let id = json!(self.next);
            self.agent
                .handle(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
            id
        }
        /// Everything up to and including the first message that fits.
        fn until(&mut self, fits: impl Fn(&Value) -> bool) -> (Value, Vec<Value>) {
            let deadline = Instant::now() + Duration::from_secs(10);
            let mut before = Vec::new();
            loop {
                self.seen.append(&mut self.agent.out);
                while !self.seen.is_empty() {
                    let message = self.seen.remove(0);
                    if fits(&message) {
                        return (message, before);
                    }
                    before.push(message);
                }
                assert!(Instant::now() < deadline, "never came; got {before:#?}");
                if let Ok(event) = self.received.recv_timeout(Duration::from_millis(20)) {
                    self.agent.event(event);
                }
            }
        }
        fn reply(&mut self, id: &Value) -> (Value, Vec<Value>) {
            self.until(|message| message["id"] == *id && message.get("method").is_none())
        }
        fn asked(&mut self) -> (Value, Vec<Value>) {
            self.until(|message| message["method"] == "session/request_permission")
        }
        fn answer(&mut self, asked: &Value, option: &str) {
            self.agent
                .handle(&json!({"jsonrpc": "2.0", "id": asked["id"],
                "result": {"outcome": {"outcome": "selected", "optionId": option}}}));
        }
        fn hello(&mut self) -> Value {
            let id = self.send(
                "initialize",
                json!({"protocolVersion": 1, "clientCapabilities": {}}),
            );
            self.reply(&id).0["result"].clone()
        }
        fn open(&mut self, folder: &Folder) -> String {
            self.hello();
            let id = self.send(
                "session/new",
                json!({"cwd": folder.work(), "mcpServers": []}),
            );
            let (reply, _) = self.reply(&id);
            reply["result"]["sessionId"]
                .as_str()
                .unwrap_or_else(|| panic!("{reply}"))
                .to_string()
        }
        fn prompt(&mut self, session: &str, words: &str) -> Value {
            self.send(
                "session/prompt",
                json!({"sessionId": session, "prompt": [{"type": "text", "text": words}]}),
            )
        }
    }
    fn updates<'a>(messages: &'a [Value], kind: &str) -> Vec<&'a Value> {
        messages
            .iter()
            .map(|message| &message["params"]["update"])
            .filter(|update| update["sessionUpdate"] == kind)
            .collect()
    }

    #[test]
    fn a_connection_begins_with_initialize_and_says_what_it_offers() {
        let folder = Folder::new("hello");
        let served = fixture(vec![]);
        let mut host = Host::new(&served, &folder, &[]);
        let early = host.send("session/new", json!({"cwd": folder.work()}));
        assert_eq!(host.reply(&early).0["error"]["code"], INVALID_REQUEST);
        let id = host.send("initialize", json!({"protocolVersion": 9}));
        let hello = host.reply(&id).0["result"].clone();
        assert_eq!(hello["protocolVersion"], 1);
        assert_eq!(hello["agentInfo"]["name"], "pitty");
        let offers = &hello["agentCapabilities"];
        assert_eq!(offers["loadSession"], true);
        assert_eq!(offers["promptCapabilities"]["embeddedContext"], true);
        for session in ["resume", "close", "fork", "additionalDirectories"] {
            assert!(offers["sessionCapabilities"][session].is_object());
        }
        // This endpoint needs no key, so there is nothing to sign in to.
        assert_eq!(hello["authMethods"], json!([]));
        let unknown = host.send("session/teleport", json!({}));
        assert_eq!(host.reply(&unknown).0["error"]["code"], NO_METHOD);
        for (frame, code) in [
            (&b"{nope"[..], -32700),
            (b"[]", INVALID_REQUEST),
            (br#"{"jsonrpc":"2.0","id":1}"#, INVALID_REQUEST),
            (br#"{"jsonrpc":"1.0","id":1,"method":"x"}"#, INVALID_REQUEST),
        ] {
            host.agent.frame(frame);
            assert_eq!(host.agent.out.pop().unwrap()["error"]["code"], code);
        }
        // Notifications and stray answers are never answered.
        host.agent
            .frame(br#"{"jsonrpc":"2.0","method":"session/unknown"}"#);
        host.agent
            .frame(br#"{"jsonrpc":"2.0","id":77,"result":{}}"#);
        host.agent.frame(b"  ");
        assert!(host.agent.out.is_empty());
        let mut private = Host::new(&served, &folder, &["--no-history"]);
        let hello = private.hello();
        assert_eq!(hello["agentCapabilities"]["loadSession"], false);
        assert!(hello["agentCapabilities"]["sessionCapabilities"]["resume"].is_null());
    }

    #[test]
    fn an_edit_waits_for_the_host_and_is_written_after_a_yes() {
        let folder = Folder::new("edit");
        let served = fixture(vec![writes("new.txt"), says("Wrote it.")]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "Write the greeting");
        let (asked, before) = host.asked();
        assert_eq!(
            updates(&before, "agent_message_chunk")[0]["content"]["text"],
            "On it."
        );
        let call = updates(&before, "tool_call")[0].clone();
        let path = folder.work().join("new.txt");
        assert_eq!(
            (&call["kind"], &call["status"]),
            (&json!("edit"), &json!("pending"))
        );
        assert_eq!(call["locations"][0]["path"], json!(path));
        let subject = &asked["params"]["toolCall"];
        assert_eq!(subject["toolCallId"], call["toolCallId"]);
        assert_eq!(
            subject["content"],
            json!([{"type": "diff", "path": path, "oldText": null, "newText": "Hello.\n"}])
        );
        let kinds: Vec<&str> = asked["params"]["options"]
            .as_array()
            .unwrap()
            .iter()
            .map(|option| option["kind"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["allow_once", "allow_always", "reject_once"]);
        assert!(!path.exists(), "nothing is written before the answer");
        host.answer(&asked, ONCE);
        let (reply, after) = host.reply(&prompt);
        assert_eq!(reply["result"]["stopReason"], "end_turn");
        assert_eq!(fs::read_to_string(&path).unwrap(), "Hello.\n");
        let states: Vec<&Value> = updates(&after, "tool_call_update")
            .iter()
            .map(|update| &update["status"])
            .collect();
        assert_eq!(states, [&json!("in_progress"), &json!("completed")]);
        // The difference stays on the call, with the outcome under it.
        let done = updates(&after, "tool_call_update")[1];
        assert_eq!(done["content"][0]["type"], "diff");
        assert!(done["content"][1]["content"]["text"].is_string());
        assert_eq!(
            updates(&after, "agent_message_chunk")[0]["content"]["text"],
            "Wrote it."
        );
    }

    #[test]
    fn only_a_choice_that_says_yes_is_a_yes() {
        for option in [REJECT, "yes", "allow_once", ""] {
            let folder = Folder::new("no");
            let served = fixture(vec![writes("new.txt"), says("Left it.")]);
            let mut host = Host::new(&served, &folder, &[]);
            let session = host.open(&folder);
            let prompt = host.prompt(&session, "Write the greeting");
            let (asked, _) = host.asked();
            host.answer(&asked, option);
            let (reply, after) = host.reply(&prompt);
            assert_eq!(reply["result"]["stopReason"], "end_turn", "{option}");
            assert_eq!(updates(&after, "tool_call_update")[0]["status"], "failed");
            assert!(!folder.work().join("new.txt").exists(), "{option}");
            // The model is told, so it can go on another way.
            let told = served.requests()[1].json()["messages"].to_string();
            assert!(told.contains("declined"), "{told}");
        }
    }

    #[test]
    fn yes_to_the_session_stops_asking_and_the_host_can_switch_back() {
        let folder = Folder::new("always");
        let served = fixture(vec![
            writes("one.txt"),
            writes("two.txt"),
            says("Both."),
            writes("three.txt"),
            says("Left it."),
        ]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "Write two");
        let (asked, _) = host.asked();
        host.answer(&asked, ALWAYS);
        let (_, after) = host.reply(&prompt);
        assert!(
            !after
                .iter()
                .any(|message| message["method"] == "session/request_permission")
        );
        assert_eq!(
            updates(&after, "current_mode_update")[0]["currentModeId"],
            "auto"
        );
        assert!(folder.work().join("one.txt").exists() && folder.work().join("two.txt").exists());
        let id = host.send(
            "session/set_config_option",
            json!({"sessionId": session, "configId": "mode", "value": "ask"}),
        );
        let options = &host.reply(&id).0["result"]["configOptions"];
        assert_eq!(options[0]["currentValue"], "ask");
        let prompt = host.prompt(&session, "Write a third");
        let (asked, _) = host.asked();
        host.answer(&asked, REJECT);
        host.reply(&prompt);
        assert!(!folder.work().join("three.txt").exists());
        // What Organize's agents page asks every program it holds.
        for (method, params) in [
            (
                "session/set_config_option",
                json!({"sessionId": session, "configId": "mode", "value": "default"}),
            ),
            (
                "session/set_config_option",
                json!({"sessionId": session, "configId": "model", "value": "x"}),
            ),
            (
                "session/set_mode",
                json!({"sessionId": session, "modeId": "code"}),
            ),
        ] {
            let id = host.send(method, params);
            assert_eq!(host.reply(&id).0["error"]["code"], INVALID_PARAMS);
        }
        let id = host.send(
            "session/set_mode",
            json!({"sessionId": session, "modeId": "auto"}),
        );
        assert_eq!(host.reply(&id).0["result"], json!({}));
    }

    #[test]
    fn canceling_answers_the_prompt_and_writes_nothing() {
        let folder = Folder::new("cancel");
        let served = fixture(vec![writes("new.txt"), says("Again.")]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "Write the greeting");
        let (asked, _) = host.asked();
        // One prompt at a time.
        let second = host.prompt(&session, "And another");
        assert_eq!(host.reply(&second).0["error"]["code"], INVALID_REQUEST);
        host.agent.handle(
            &json!({"jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}}),
        );
        // A yes that crosses the cancellation comes too late.
        host.answer(&asked, ONCE);
        let (reply, _) = host.reply(&prompt);
        assert_eq!(reply["result"]["stopReason"], "cancelled");
        assert!(!folder.work().join("new.txt").exists());
        let next = host.prompt(&session, "Go on");
        assert_eq!(host.reply(&next).0["result"]["stopReason"], "end_turn");
        let told = served.requests()[1].json()["messages"].to_string();
        assert!(told.contains("The user stopped this"), "{told}");
    }

    #[test]
    fn a_session_goes_on_in_a_new_process_and_can_be_copied() {
        let folder = Folder::new("resume");
        let served = fixture(vec![
            calls("list_files", json!({})),
            says("Nothing there."),
            says("As I said."),
            says("In the copy."),
        ]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "What is here?");
        host.reply(&prompt);
        drop(host);
        let mut host = Host::new(&served, &folder, &[]);
        host.hello();
        let place = json!({"sessionId": session, "cwd": folder.work(), "mcpServers": []});
        let id = host.send("session/resume", place.clone());
        let (reply, before) = host.reply(&id);
        assert!(reply["result"].is_object() && before.is_empty(), "{reply}");
        let prompt = host.prompt(&session, "And now?");
        assert_eq!(host.reply(&prompt).0["result"]["stopReason"], "end_turn");
        let sent = served.requests()[2].json()["messages"].to_string();
        assert!(sent.contains("What is here?") && sent.contains("Nothing there."));
        // Loading tells the whole conversation again, then answers.
        let id = host.send("session/load", place.clone());
        let (reply, before) = host.reply(&id);
        assert!(reply["result"].is_object());
        let words = |kind: &str| -> Vec<String> {
            updates(&before, kind)
                .iter()
                .map(|update| update["content"]["text"].as_str().unwrap().to_string())
                .collect()
        };
        assert_eq!(words("user_message_chunk"), ["What is here?", "And now?"]);
        assert_eq!(
            words("agent_message_chunk"),
            ["On it.", "Nothing there.", "As I said."]
        );
        assert_eq!(updates(&before, "tool_call")[0]["name"], "list_files");
        assert_eq!(
            updates(&before, "tool_call")[0]["toolCallId"],
            updates(&before, "tool_call_update")[0]["toolCallId"]
        );
        let id = host.send("session/fork", place);
        let copy = host.reply(&id).0["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        assert_ne!(copy, session);
        let prompt = host.prompt(&copy, "Only here");
        host.reply(&prompt);
        assert_eq!(host.agent.sessions[&copy].chat.messages.len(), 6);
        assert_eq!(host.agent.sessions[&session].chat.messages.len(), 4);
        for bad in ["1-1", "../chats", ""] {
            let id = host.send(
                "session/resume",
                json!({"sessionId": bad, "cwd": folder.work()}),
            );
            let error = host.reply(&id).0["error"].clone();
            assert_eq!(
                (&error["code"], &error["data"]["sessionId"]),
                (&json!(NOT_FOUND), &json!(bad))
            );
        }
    }

    #[test]
    fn closing_stops_the_work_and_answers_in_order() {
        let folder = Folder::new("close");
        let served = fixture(vec![writes("new.txt")]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "Write the greeting");
        host.asked();
        let close = host.send("session/close", json!({"sessionId": session}));
        let (closed, before) = host.reply(&close);
        assert_eq!(closed["result"], json!({}));
        assert!(
            before
                .iter()
                .any(|m| m["id"] == prompt && m["result"]["stopReason"] == "cancelled")
        );
        assert!(host.agent.idle() && host.agent.sessions.is_empty());
        let again = host.send("session/close", json!({"sessionId": session}));
        assert_eq!(host.reply(&again).0["result"], json!({}));
        let late = host.prompt(&session, "Hello?");
        assert_eq!(host.reply(&late).0["error"]["code"], NOT_FOUND);
    }

    #[test]
    fn commands_show_what_they_run_and_failures_say_why() {
        let folder = Folder::new("command");
        let served = fixture(vec![
            calls(
                "run_command",
                json!({"command": "printf 'a ``` b'; exit 3"}),
            ),
            says("It failed."),
            Answer::new(500, json!({"error": {"message": "The model is down."}})),
        ]);
        let mut host = Host::new(&served, &folder, &[]);
        let session = host.open(&folder);
        let prompt = host.prompt(&session, "Run it");
        let (asked, _) = host.asked();
        let subject = &asked["params"]["toolCall"];
        assert_eq!(subject["kind"], "execute");
        assert_eq!(subject["title"], "printf 'a ``` b'; exit 3");
        assert_eq!(subject["rawInput"]["command"], "printf 'a ``` b'; exit 3");
        let shown = subject["content"][0]["content"]["text"].as_str().unwrap();
        // The fence is longer than any in the text, so none of it can end early.
        assert!(shown.starts_with("````\n") && shown.contains("Runs with your OS permissions"));
        host.answer(&asked, ONCE);
        let (_, after) = host.reply(&prompt);
        let done = updates(&after, "tool_call_update")[1];
        assert_eq!(done["status"], "failed");
        assert!(
            done["content"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("Exit 3")
        );
        // A request that fails before anything ran leaves no turn behind.
        let prompt = host.prompt(&session, "Again");
        let error = host.reply(&prompt).0["error"].clone();
        assert_eq!(error["code"], INTERNAL);
        assert!(
            error["message"]
                .as_str()
                .unwrap()
                .contains("The model is down.")
        );
        assert_eq!(host.agent.sessions[&session].chat.messages.len(), 2);
    }

    #[test]
    fn a_host_can_hand_over_its_own_tools() {
        let folder = Folder::new("servers");
        let script = r#"read a; echo '{"jsonrpc":"2.0","id":0,"result":{}}'; read b; read c; echo '{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"git","description":"Shows git.","inputSchema":{"type":"object"}}]}}'; read d; echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"clean"}]}}'; read e"#;
        let served = fixture(vec![calls("hottub__git", json!({})), says("Clean.")]);
        let mut host = Host::new(&served, &folder, &[]);
        host.hello();
        let id = host.send(
            "session/new",
            json!({"cwd": folder.work(), "mcpServers": [
                {"name": "hottub", "command": "/bin/sh", "args": ["-c", script], "env": []}
            ]}),
        );
        let session = host.reply(&id).0["result"]["sessionId"]
            .as_str()
            .unwrap()
            .to_string();
        let prompt = host.prompt(&session, "Is it clean?");
        let (asked, _) = host.asked();
        assert_eq!(asked["params"]["toolCall"]["title"], "hottub: git");
        assert_eq!(
            asked["params"]["toolCall"]["rawInput"],
            json!({"server": "hottub", "tool": "git", "arguments": {}})
        );
        host.answer(&asked, ONCE);
        assert_eq!(host.reply(&prompt).0["result"]["stopReason"], "end_turn");
        assert!(
            served.requests()[1].json()["messages"]
                .to_string()
                .contains("clean")
        );
        for bad in [
            json!({"cwd": "work"}),
            json!({"cwd": folder.0.join("missing")}),
            json!({}),
            json!({"cwd": folder.work(), "mcpServers": [{"type": "http", "name": "x", "url": "https://example.com"}]}),
        ] {
            let id = host.send("session/new", bad.clone());
            assert_eq!(host.reply(&id).0["error"]["code"], INVALID_PARAMS, "{bad}");
        }
    }

    #[test]
    fn prompts_carry_links_embedded_text_and_images() {
        let parsed = message(&json!([
            {"type": "text", "text": "Compare "},
            {"type": "resource_link", "uri": "file:///w/a%20b.rs", "name": "a b.rs"},
            {"type": "text", "text": " with "},
            {"type": "resource", "resource": {"uri": "file:///w/c.rs", "text": "fn main() {}"}},
            {"type": "image", "mimeType": "image/png", "data": "aGk="}
        ]))
        .unwrap();
        assert_eq!(parsed.content, "Compare /w/a b.rs with /w/c.rs");
        assert_eq!(parsed.attachments.len(), 2);
        assert_eq!(parsed.attachments[0].data, "fn main() {}");
        let image = message(&json!([{"type": "image", "mimeType": "image/png", "data": "aGk="}]));
        assert_eq!(
            image.unwrap().content,
            "Please describe the attached files."
        );
        for bad in [
            json!("hello"),
            json!([]),
            json!([{"type": "text", "text": "  "}]),
            json!([{"type": "audio", "mimeType": "audio/wav", "data": "aGk="}]),
            json!([{"type": "image", "mimeType": "image/svg+xml", "data": "aGk="}]),
            json!([{"type": "image", "mimeType": "image/png", "data": "not base64!"}]),
            json!([{"type": "resource", "resource": {"uri": "file:///w/c.bin", "blob": "aGk="}}]),
        ] {
            assert_eq!(message(&bad).unwrap_err().code, INVALID_PARAMS, "{bad}");
        }
    }

    #[test]
    fn a_missing_key_is_a_sign_in_the_host_can_offer() {
        let folder = Folder::new("key");
        let key = folder.0.join("key.env");
        let args = Args::try_parse_from([
            "pitty",
            "--acp",
            "--interface",
            "openai",
            "--model",
            "gpt-4.1-mini",
            "--no-history",
            "--key-file",
            key.to_str().unwrap(),
        ])
        .unwrap();
        let (events, _received) = mpsc::sync_channel(8);
        let mut agent = Agent::new(args, None, events);
        let mut ask = |method: &str, params: Value| {
            agent.handle(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}));
            agent.out.pop().unwrap()
        };
        let hello = ask(
            "initialize",
            json!({"protocolVersion": 1, "clientCapabilities": {"auth": {"terminal": true}}}),
        );
        let methods = &hello["result"]["authMethods"];
        assert_eq!(methods[0]["type"], "terminal");
        assert_eq!(methods[0]["args"], json!(["--login"]));
        let new = json!({"cwd": folder.work(), "mcpServers": []});
        assert_eq!(ask("session/new", new.clone())["error"]["code"], SIGN_IN);
        let key_method = json!({"methodId": "pitty-key"});
        assert_eq!(
            ask("authenticate", key_method.clone())["error"]["code"],
            SIGN_IN
        );
        fs::write(&key, "OPENAI_API_KEY=sk-fixture\n").unwrap();
        assert_eq!(ask("authenticate", key_method)["result"], json!({}));
        assert!(ask("session/new", new)["result"]["sessionId"].is_string());
        assert_eq!(
            ask("authenticate", json!({"methodId": "other"}))["error"]["code"],
            INVALID_PARAMS
        );
    }

    #[test]
    fn the_connection_ends_with_its_input_and_stops_what_runs() {
        use std::{io::Write, os::fd::FromRawFd};
        fn pipe() -> (fs::File, fs::File) {
            let mut fds = [0; 2];
            // SAFETY: pipe fills two descriptors that these files then own.
            unsafe {
                assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
                (fs::File::from_raw_fd(fds[0]), fs::File::from_raw_fd(fds[1]))
            }
        }
        let folder = Folder::new("end");
        let served = fixture(vec![writes("new.txt")]);
        let host = Host::new(&served, &folder, &["--no-history"]);
        let (input, mut to_agent) = pipe();
        let (from_agent, output) = pipe();
        let transport = Transport::new(output, "ACP", STALL_LIMIT).unwrap();
        let Host {
            agent, received, ..
        } = host;
        let served_connection =
            std::thread::spawn(move || serve(agent, received, input, transport, || false));
        let mut lines = io::BufRead::lines(BufReader::new(from_agent));
        let mut next = || serde_json::from_str::<Value>(&lines.next().unwrap().unwrap()).unwrap();
        writeln!(
            to_agent,
            "{}\n{}",
            json!({"jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {"protocolVersion": 1}}),
            json!({"jsonrpc": "2.0", "id": 1, "method": "session/new", "params": {"cwd": folder.work(), "mcpServers": []}})
        )
        .unwrap();
        assert_eq!(next()["result"]["protocolVersion"], 1);
        let session = next()["result"]["sessionId"].clone();
        writeln!(
            to_agent,
            "{}",
            json!({"jsonrpc": "2.0", "id": 2, "method": "session/prompt",
                "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Write"}]}})
        )
        .unwrap();
        while next()["method"] != "session/request_permission" {}
        // The host goes away with a review open: that is a no.
        drop(to_agent);
        let last = loop {
            let message = next();
            if message["id"] == 2 {
                break message;
            }
        };
        assert_eq!(last["result"]["stopReason"], "cancelled");
        served_connection.join().unwrap().unwrap();
        assert!(!folder.work().join("new.txt").exists());
    }
}
