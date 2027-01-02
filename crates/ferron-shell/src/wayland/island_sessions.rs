//! Claude Code sessions. Each one is the installed `claude` program in a folder of its own, which
//! keeps running while the island is closed. Claude Code asks before it changes anything, as set
//! up by the user, and only a click or Enter in the island answers it.
use super::answer::{Layout, Style};
use super::*;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

pub(super) const MAX_SESSIONS: usize = 8;
const MAX_BLOCKS: usize = 300;
/// Claude Code needs about 200 MB, so a session that isn't used stops. The next message resumes it.
const SLEEP: Duration = Duration::from_secs(20 * 60);
/// A click or Enter that was meant for something else must not allow anything.
const SETTLE: Duration = Duration::from_millis(700);
const MAX_CARD_LINES: usize = 400;

/// A message from a session: its key, the run of its program, and what happened.
pub(in crate::wayland) type Message = (u64, u64, Event);

#[derive(Debug, PartialEq)]
pub(in crate::wayland) enum Event {
    /// The name of the conversation, to resume it later.
    Conversation(String),
    /// Claude started to answer.
    Busy,
    Delta(String),
    Text(String),
    Tool(String, Value),
    Ask(Ask),
    /// The question was answered elsewhere.
    Cancel(String),
    Done(Option<String>),
    /// The program ended, with its last error.
    Exit(String),
    /// Folders for the picker.
    Folders(Vec<PathBuf>),
}

#[derive(Clone, Debug, PartialEq)]
pub(in crate::wayland) struct Ask {
    id: String,
    tool: String,
    input: Value,
    /// A rule for the rest of the session, and what it allows.
    pub always: Option<(Value, String)>,
    since: Instant,
}

impl Ask {
    fn read(value: &Value) -> Option<Self> {
        let request = &value["request"];
        Some(Self {
            id: value["request_id"].as_str()?.into(),
            tool: request["tool_name"].as_str()?.into(),
            input: request["input"].clone(),
            always: always(&request["permission_suggestions"][0]),
            since: Instant::now(),
        })
    }

    pub fn title(&self) -> String {
        match self.tool.as_str() {
            "Bash" => "Run this command?".into(),
            "Write" => "Write this file?".into(),
            "Edit" | "MultiEdit" | "NotebookEdit" => "Change this file?".into(),
            "WebFetch" | "WebSearch" => "Use the web?".into(),
            "ExitPlanMode" => "Start with this plan?".into(),
            tool => format!("Use {tool}?"),
        }
    }

    /// Everything that would be allowed, with a label.
    fn card(&self, folder: &Path) -> (String, String) {
        let text = |name: &str| self.input[name].as_str().unwrap_or_default();
        let (label, body) = match self.tool.as_str() {
            "Bash" => ("command".into(), text("command").to_owned()),
            "Write" => (near(text("file_path"), folder), text("content").to_owned()),
            "Edit" => {
                let marked = |mark: &str, text: &str| text.lines().map(|l| format!("{mark} {l}\n")).collect::<String>();
                let every = if self.input["replace_all"] == true { "Everywhere in the file:\n" } else { "" };
                let body = format!("{every}{}{}", marked("-", text("old_string")), marked("+", text("new_string")));
                (near(text("file_path"), folder), body)
            }
            "ExitPlanMode" => ("plan".into(), text("plan").to_owned()),
            tool => (tool.to_owned(), serde_json::to_string_pretty(&self.input).unwrap_or_default()),
        };
        let lines = body.lines().count();
        let mut body = body.lines().take(MAX_CARD_LINES).collect::<Vec<_>>().join("\n");
        if lines > MAX_CARD_LINES {
            body.push_str(&format!("\n… {} more lines are not shown here", lines - MAX_CARD_LINES));
        }
        (clean(&label), clean(&body))
    }
}

/// Reads the first rule that Claude Code suggests. It never outlives the session.
fn always(rule: &Value) -> Option<(Value, String)> {
    let what = match rule["type"].as_str()? {
        "addRules" if rule["behavior"] == "allow" => {
            let rules = rule["rules"].as_array()?;
            let names: Vec<String> = rules
                .iter()
                .map(|r| {
                    let tool = r["toolName"].as_str().unwrap_or("?");
                    r["ruleContent"].as_str().map_or_else(|| format!("every use of {tool}"), |c| format!("{tool}: {c}"))
                })
                .collect();
            (!names.is_empty()).then(|| names.join(", "))?
        }
        "setMode" if rule["mode"] == "acceptEdits" => "all file edits in this folder".into(),
        _ => return None,
    };
    let mut rule = rule.clone();
    rule["destination"] = json!("session");
    Some((rule, clean(&what)))
}

/// Hidden characters could make a command look different from what it is.
fn clean(text: &str) -> String {
    text.chars()
        .filter(|c| {
            (!c.is_control() || matches!(c, '\n' | '\t'))
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .collect()
}

/// A path as seen from the folder of the session.
fn near(path: &str, folder: &Path) -> String {
    match Path::new(path).strip_prefix(folder) {
        Ok(rest) if !rest.as_os_str().is_empty() => rest.display().to_string(),
        _ => short(Path::new(path)),
    }
}

pub(super) fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

/// A path with "~" for the home folder.
pub(super) fn short(path: &Path) -> String {
    match path.strip_prefix(home()) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) if !home().as_os_str().is_empty() => format!("~/{}", rest.display()),
        _ => path.display().to_string(),
    }
}

/// What a tool works on, in one line.
fn detail(input: &Value, folder: &Path) -> String {
    for name in ["file_path", "notebook_path", "path"] {
        if let Some(path) = input[name].as_str() {
            return near(path, folder);
        }
    }
    let known = ["command", "pattern", "query", "url", "description", "skill", "prompt"].iter().find_map(|n| input[*n].as_str());
    let text = known.or_else(|| input.as_object()?.values().find_map(Value::as_str)).unwrap_or_default();
    clean(&text.split_whitespace().take(40).collect::<Vec<_>>().join(" "))
}

fn read(line: &str) -> Vec<Event> {
    let Ok(value) = serde_json::from_str::<Value>(line) else { return Vec::new() };
    // Helpers of Claude work on their own. Only what they ask for is shown.
    let own = value["parent_tool_use_id"].is_null();
    match value["type"].as_str().unwrap_or_default() {
        "system" if value["subtype"] == "init" => {
            value["session_id"].as_str().map(|id| Event::Conversation(id.into())).into_iter().collect()
        }
        "stream_event" if own => match value["event"]["type"].as_str() {
            Some("message_start") => vec![Event::Busy],
            Some("content_block_delta") => {
                value["event"]["delta"]["text"].as_str().map(|t| Event::Delta(t.into())).into_iter().collect()
            }
            _ => Vec::new(),
        },
        "assistant" if own => value["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|part| match part["type"].as_str()? {
                "text" => Some(Event::Text(part["text"].as_str()?.into())),
                "tool_use" => Some(Event::Tool(part["name"].as_str()?.into(), part["input"].clone())),
                _ => None,
            })
            .collect(),
        "control_request" if value["request"]["subtype"] == "can_use_tool" => Ask::read(&value).map(Event::Ask).into_iter().collect(),
        "control_cancel_request" => value["request_id"].as_str().map(|id| Event::Cancel(id.into())).into_iter().collect(),
        "result" => {
            let failed = value["is_error"] == true || value["subtype"] != "success";
            let text = value["result"].as_str().or_else(|| value["errors"][0].as_str()).unwrap_or("Claude Code stopped with an error.");
            vec![Event::Done(failed.then(|| clean(text)))]
        }
        _ => Vec::new(),
    }
}

/// The installed Claude Code. Services don't always have the user's own programs in their path.
pub(super) fn claude() -> Option<PathBuf> {
    let own = [".local/bin", ".claude/local", ".npm-global/bin"].map(|p| home().join(p));
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .chain(own)
        .map(|dir| dir.join("claude"))
        .find(|path| path.is_file())
}

struct Process {
    run: u64,
    /// Lines for the program. Dropping this ends it after its current work.
    input: mpsc::Sender<String>,
    child: Arc<Mutex<Child>>,
    working: Arc<AtomicBool>,
}

impl Process {
    fn start(program: &Path, key: u64, run: u64, folder: &Path, resume: Option<&str>, tx: &Sender<Message>) -> std::io::Result<Self> {
        let mut command = Command::new(program);
        command
            .args(["-p", "--input-format", "stream-json", "--output-format", "stream-json", "--verbose"])
            // Without this tool Claude asks in its answer, where the user can write back.
            .args(["--include-partial-messages", "--permission-prompt-tool", "stdio", "--disallowedTools=AskUserQuestion"])
            .current_dir(folder)
            .env_remove("CLAUDECODE")
            .env_remove("CLAUDE_CODE_ENTRYPOINT")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(id) = resume {
            command.args(["--resume", id]);
        }
        let mut child = command.spawn()?;
        let missing = || std::io::Error::other("no pipe");
        let mut stdin = child.stdin.take().ok_or_else(missing)?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;
        let child = Arc::new(Mutex::new(child));
        let working = Arc::new(AtomicBool::new(true));
        let (input, lines) = mpsc::channel::<String>();
        let busy = working.clone();
        thread::spawn(move || {
            loop {
                match lines.recv_timeout(SLEEP) {
                    Ok(line) if writeln!(stdin, "{line}").is_ok() => {}
                    Err(mpsc::RecvTimeoutError::Timeout) if busy.load(Ordering::Relaxed) => {}
                    _ => return,
                }
            }
        });
        let errors = thread::spawn(move || {
            BufReader::new(stderr).lines().map_while(Result::ok).filter(|l| !l.trim().is_empty()).last().unwrap_or_default()
        });
        let (tx, ended) = (tx.clone(), child.clone());
        thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                for event in read(&line) {
                    if tx.send((key, run, event)).is_err() {
                        return;
                    }
                }
            }
            let _ = ended.lock().unwrap().wait();
            let _ = tx.send((key, run, Event::Exit(clean(&errors.join().unwrap_or_default()))));
        });
        Ok(Self { run, input, child, working })
    }

    fn send(&self, value: &Value) {
        let _ = self.input.send(value.to_string());
    }

    /// Ends the program, by force if it takes too long.
    fn end(self) {
        let child = self.child;
        drop(self.input);
        thread::spawn(move || {
            for _ in 0..50 {
                thread::sleep(Duration::from_millis(100));
                if child.try_lock().is_ok_and(|mut c| matches!(c.try_wait(), Ok(Some(_)))) {
                    return;
                }
            }
            if let Ok(mut child) = child.try_lock() {
                let _ = child.kill();
            }
        });
    }
}

#[derive(Debug)]
enum Block {
    User(String),
    Text(String),
    Tool(String, String),
    Card(String, String),
    Note(String),
}

pub(super) struct Session {
    pub key: u64,
    pub folder: PathBuf,
    conversation: Option<String>,
    /// The conversation is from before, so it may be gone.
    resuming: bool,
    process: Option<Process>,
    blocks: Vec<Block>,
    /// The answer that is still being written.
    partial: String,
    pub layout: Layout,
    /// How many blocks the layout has for good, and where they end in it.
    fixed: (usize, answer::Mark),
    dirty: bool,
    pub working: bool,
    stopping: bool,
    asks: VecDeque<Ask>,
    /// It finished or asked while nobody looked.
    pub unread: bool,
    /// Follow new text at the end.
    pub stick: bool,
    pub draft: String,
    pub pastes: Vec<String>,
}

impl Session {
    fn new(key: u64, folder: PathBuf, conversation: Option<String>) -> Self {
        let layout = Layout::transcript();
        let mut session = Self {
            key,
            folder,
            resuming: conversation.is_some(),
            conversation,
            process: None,
            blocks: Vec::new(),
            partial: String::new(),
            fixed: (0, layout.mark()),
            layout,
            dirty: false,
            working: false,
            stopping: false,
            asks: VecDeque::new(),
            unread: false,
            stick: true,
            draft: String::new(),
            pastes: Vec::new(),
        };
        if session.resuming {
            session.push(Block::Note("Your earlier conversation goes on here.".into()));
        }
        session
    }

    fn name(&self) -> String {
        self.folder.file_name().map_or_else(|| short(&self.folder), |n| n.to_string_lossy().into_owned())
    }

    pub fn ask(&self) -> Option<&Ask> {
        self.asks.front()
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.is_empty() && self.partial.is_empty()
    }

    fn push(&mut self, block: Block) {
        self.blocks.push(block);
        if self.blocks.len() > MAX_BLOCKS {
            self.blocks.drain(..MAX_BLOCKS / 3);
            self.layout = Layout::transcript();
            self.fixed = (0, self.layout.mark());
        }
        self.dirty = true;
    }

    fn set_working(&mut self, on: bool) {
        self.working = on;
        if let Some(process) = &self.process {
            process.working.store(on, Ordering::Relaxed);
        }
    }

    /// Lays out what is new.
    pub fn prepare(&mut self, fonts: &mut Fonts) {
        if !std::mem::take(&mut self.dirty) {
            return;
        }
        self.layout.rewind(self.fixed.1);
        for block in &self.blocks[self.fixed.0..] {
            match block {
                Block::User(text) => self.layout.line(fonts, Style::Bold, Some("›"), text),
                Block::Text(text) => self.layout.markdown(fonts, text),
                Block::Tool(name, detail) => self.layout.step(fonts, name, detail),
                Block::Card(label, text) => self.layout.code(fonts, label, text),
                Block::Note(text) => self.layout.line(fonts, Style::Note, None, text),
            }
        }
        self.fixed = (self.blocks.len(), self.layout.mark());
        if !self.partial.is_empty() {
            self.layout.markdown(fonts, &self.partial);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Conversation(id) => {
                self.conversation = Some(id);
                self.resuming = false;
            }
            Event::Busy => {
                self.partial.clear();
                self.set_working(true);
            }
            Event::Delta(text) => {
                self.partial.push_str(&text);
                self.dirty = true;
            }
            Event::Text(text) => {
                self.partial.clear();
                if !text.trim().is_empty() {
                    self.push(Block::Text(text));
                }
            }
            Event::Tool(name, input) => {
                let detail = detail(&input, &self.folder);
                self.push(Block::Tool(clean(&name), detail));
            }
            Event::Ask(ask) => {
                let (label, text) = ask.card(&self.folder);
                self.push(Block::Card(label, text));
                if let Some((_, what)) = &ask.always {
                    self.push(Block::Note(format!("“Always” also allows, until this session stops: {what}")));
                }
                self.asks.push_back(ask);
                self.stick = true;
            }
            Event::Cancel(id) => self.asks.retain(|a| a.id != id),
            Event::Done(error) => {
                self.finish_partial();
                self.asks.clear();
                self.set_working(false);
                if std::mem::take(&mut self.stopping) {
                    self.push(Block::Note("Stopped.".into()));
                } else if let Some(error) = error {
                    self.push(Block::Note(error));
                }
            }
            Event::Exit(error) => {
                self.finish_partial();
                self.process = None;
                self.asks.clear();
                let stopped = std::mem::take(&mut self.stopping);
                if std::mem::take(&mut self.working) && !stopped {
                    let gone = self.resuming && error.contains("No conversation found");
                    if gone {
                        self.conversation = None;
                        self.resuming = false;
                    }
                    self.push(Block::Note(if gone {
                        "The earlier conversation is gone. Send your message again to start a new one.".into()
                    } else if error.is_empty() {
                        "Claude Code stopped. Your next message continues the conversation.".into()
                    } else {
                        error
                    }));
                }
            }
            Event::Folders(_) => {}
        }
    }

    fn finish_partial(&mut self) {
        let text = std::mem::take(&mut self.partial);
        if !text.trim().is_empty() {
            self.push(Block::Text(text));
        }
    }
}

/// What the closed island says about Claude Code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Notice {
    Asks,
    Done,
    Working,
}

pub(super) struct Sessions {
    tx: Sender<Message>,
    next: u64,
    loaded: bool,
    pub list: Vec<Session>,
    pub active: usize,
    /// Folders that were used before, the newest first.
    used: Vec<PathBuf>,
    /// Folders that can be suggested.
    pub known: Vec<PathBuf>,
    /// Where the open folders are kept. `None` in tests.
    file: Option<PathBuf>,
}

impl Sessions {
    pub fn new(tx: Sender<Message>) -> Self {
        let file = crate::dynamic_island::path().with_file_name("claude-code.json");
        Self { tx, next: 0, loaded: false, list: Vec::new(), active: 0, used: Vec::new(), known: Vec::new(), file: Some(file) }
    }

    /// Brings back the folders from last time. No program starts before the first message.
    pub fn load(&mut self) {
        if !std::mem::replace(&mut self.loaded, true) {
            let saved = self.file.as_ref().and_then(|f| std::fs::read(f).ok());
            let saved: Value = saved.and_then(|s| serde_json::from_slice(&s).ok()).unwrap_or_default();
            for open in saved["open"].as_array().into_iter().flatten().take(MAX_SESSIONS) {
                let folder = PathBuf::from(open["folder"].as_str().unwrap_or_default());
                let id = open["conversation"].as_str().filter(|id| id.chars().all(|c| c.is_ascii_hexdigit() || c == '-'));
                if folder.is_absolute() && folder.is_dir() {
                    self.next += 1;
                    self.list.push(Session::new(self.next, folder, id.filter(|id| id.len() == 36).map(str::to_owned)));
                }
            }
            self.used = saved["used"].as_array().into_iter().flatten().filter_map(|f| f.as_str().map(PathBuf::from)).collect();
        }
    }

    /// Looks for folders in the background.
    pub fn find_folders(&self) {
        let (tx, used) = (self.tx.clone(), self.used.clone());
        thread::spawn(move || tx.send((0, 0, Event::Folders(folders(&home(), used)))));
    }

    fn save(&self) {
        let Some(file) = &self.file else { return };
        let open: Vec<Value> =
            self.list.iter().map(|s| json!({"folder": s.folder, "conversation": s.conversation})).collect();
        let text = json!({"open": open, "used": self.used}).to_string();
        let new = file.with_extension("json.new");
        if let Err(error) = std::fs::write(&new, text).and_then(|_| std::fs::rename(&new, file)) {
            eprintln!("Claude Code sessions were not saved: {error}");
        }
    }

    pub fn current(&self) -> Option<&Session> {
        self.list.get(self.active)
    }

    pub fn current_mut(&mut self) -> Option<&mut Session> {
        self.list.get_mut(self.active)
    }

    /// The name of a tab. Two sessions in one folder get numbers.
    pub fn name(&self, index: usize) -> String {
        let name = self.list[index].name();
        match self.list[..index].iter().filter(|s| s.name() == name).count() {
            0 => name,
            n => format!("{name} {}", n + 1),
        }
    }

    pub fn open(&mut self, folder: &Path) -> Result<(), &'static str> {
        if self.list.len() >= MAX_SESSIONS {
            return Err("Eight sessions are the limit.");
        }
        let folder = folder.canonicalize().ok().filter(|f| f.is_dir()).ok_or("That folder doesn't exist.")?;
        self.next += 1;
        self.used.retain(|f| *f != folder);
        self.used.insert(0, folder.clone());
        self.used.truncate(20);
        self.list.push(Session::new(self.next, folder, None));
        self.active = self.list.len() - 1;
        self.save();
        Ok(())
    }

    pub fn close(&mut self, key: u64) -> Result<(), &'static str> {
        let Some(at) = self.list.iter().position(|s| s.key == key) else { return Ok(()) };
        if self.list[at].working {
            return Err("Stop it before you close it.");
        }
        if let Some(process) = self.list.remove(at).process {
            process.end();
        }
        if self.active > at || self.active >= self.list.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.save();
        Ok(())
    }

    /// Sends the user's own words to the open session. `shown` is their short form.
    pub fn send(&mut self, shown: &str, text: &str) -> Result<(), &'static str> {
        let tx = self.tx.clone();
        let Some(session) = self.list.get_mut(self.active) else { return Err("Choose a folder first.") };
        if session.process.is_none() {
            let program = claude().ok_or("Claude Code is not installed.")?;
            self.next += 1;
            let started = Process::start(&program, session.key, self.next, &session.folder, session.conversation.as_deref(), &tx);
            session.process = Some(started.map_err(|_| "Claude Code could not start.")?);
            session.resuming = session.conversation.is_some();
        }
        session.push(Block::User(clean(shown)));
        session.stick = true;
        session.set_working(true);
        if let Some(process) = &session.process {
            process.send(&message(text));
        }
        Ok(())
    }

    pub fn stop(&mut self) {
        let Some(session) = self.list.get_mut(self.active).filter(|s| s.working) else { return };
        session.stopping = true;
        if let Some(process) = &session.process {
            for ask in session.asks.drain(..) {
                process.send(&answer(&ask, json!({"behavior": "deny", "message": "The user stopped this.", "interrupt": true})));
            }
            process.send(&json!({"type": "control_request", "request_id": "stop", "request": {"subtype": "interrupt"}}));
        }
    }

    /// Answers the question on screen. `Err` carries the user's words instead of a yes.
    pub fn decide(&mut self, always: bool, yes: Result<(), &str>) {
        let Some(session) = self.list.get_mut(self.active) else { return };
        if yes.is_ok() && session.ask().is_some_and(|a| a.since.elapsed() < SETTLE) {
            return;
        }
        let Some(ask) = session.asks.pop_front() else { return };
        let (reply, note) = match yes {
            Ok(()) => {
                let mut reply = json!({"behavior": "allow", "updatedInput": ask.input});
                match ask.always.as_ref().filter(|_| always) {
                    Some((rule, _)) => {
                        reply["updatedPermissions"] = json!([rule]);
                        (reply, "Always allowed in this session.".to_owned())
                    }
                    None => (reply, "Allowed.".to_owned()),
                }
            }
            Err("") => (json!({"behavior": "deny", "message": "The user said no."}), "Not allowed.".to_owned()),
            Err(_) => (json!({"behavior": "deny", "message": "The user said no and writes what to do instead."}), "Not allowed.".to_owned()),
        };
        if let Some(process) = &session.process {
            process.send(&answer(&ask, reply));
        }
        // The next question needs its own look.
        if let Some(next) = session.asks.front_mut() {
            next.since = Instant::now();
        }
        session.push(Block::Note(note));
        // Claude only trusts words that come as a message of the user.
        if let Err(words) = yes.map_err(str::trim)
            && !words.is_empty()
        {
            session.push(Block::User(clean(words)));
            if let Some(process) = &session.process {
                process.send(&message(words));
            }
        }
    }

    /// Handles a message. `seen` is whether the open session is on screen.
    pub fn receive(&mut self, (key, run, event): Message, seen: bool) {
        if let Event::Folders(folders) = event {
            self.known = folders;
            return;
        }
        let active = self.current().map(|s| s.key);
        let Some(session) = self.list.iter_mut().find(|s| s.key == key) else { return };
        if session.process.as_ref().is_none_or(|p| p.run != run) {
            return;
        }
        let tell = matches!(event, Event::Ask(_) | Event::Done(_)) || matches!(event, Event::Exit(_)) && session.working;
        let before = session.conversation.clone();
        session.event(event);
        session.unread |= tell && !(seen && active == Some(key));
        if session.conversation != before {
            self.save();
        }
    }

    pub fn notice(&self) -> Option<Notice> {
        let any = |test: fn(&Session) -> bool| self.list.iter().any(test);
        if any(|s| s.ask().is_some()) {
            Some(Notice::Asks)
        } else if any(|s| s.unread) {
            Some(Notice::Done)
        } else {
            any(|s| s.working).then_some(Notice::Working)
        }
    }

    /// Opens the session that waits for the user.
    pub fn go_to_news(&mut self) {
        let waiting = self.list.iter().position(|s| s.ask().is_some()).or_else(|| self.list.iter().position(|s| s.unread));
        self.active = waiting.unwrap_or(self.active);
    }
}

fn message(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": text}]}})
}

fn answer(ask: &Ask, response: Value) -> Value {
    json!({"type": "control_response", "response": {"subtype": "success", "request_id": ask.id, "response": response}})
}

/// Folders used here, then those of Claude Code itself, then projects close to home.
fn folders(home: &Path, used: Vec<PathBuf>) -> Vec<PathBuf> {
    let mut found = used;
    let own: Value = std::fs::read(home.join(".claude.json")).ok().and_then(|s| serde_json::from_slice(&s).ok()).unwrap_or_default();
    found.extend(own["projects"].as_object().into_iter().flatten().map(|(path, _)| PathBuf::from(path)));
    let mut left = 600;
    let mut next = vec![home.to_owned()];
    for _ in 0..2 {
        for folder in std::mem::take(&mut next) {
            let mut all: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten()
                .filter(|e| !e.file_name().to_string_lossy().starts_with('.') && e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .take(left)
                .collect();
            left -= all.len();
            all.sort();
            found.extend(all.iter().filter(|f| f.join(".git").exists()).cloned());
            next.extend(all);
        }
    }
    let mut seen = std::collections::HashSet::new();
    found.retain(|f| f != home && f.is_absolute() && f.is_dir() && seen.insert(f.clone()));
    found
}

/// Folders that fit what was typed: a path to complete, or a part of a name.
pub(super) fn matching(typed: &str, known: &[PathBuf]) -> Vec<PathBuf> {
    let typed = typed.trim();
    let path = match typed.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => Some(home().join(rest.trim_start_matches('/'))),
        _ => typed.starts_with('/').then(|| PathBuf::from(typed)),
    };
    let Some(path) = path else {
        let words: Vec<String> = typed.to_lowercase().split_whitespace().map(str::to_owned).collect();
        let mut fits: Vec<PathBuf> = known
            .iter()
            .filter(|f| {
                let name = short(f).to_lowercase();
                words.iter().all(|w| name.contains(w.as_str()))
            })
            .cloned()
            .collect();
        // A name that is exactly right comes first.
        fits.sort_by_key(|f| f.file_name().is_none_or(|n| n.to_string_lossy().to_lowercase() != typed.to_lowercase()));
        return fits;
    };
    let whole = typed.ends_with('/') || typed == "~";
    let (parent, start) = if whole { (path.as_path(), String::new()) } else {
        (path.parent().unwrap_or(&path), path.file_name().unwrap_or_default().to_string_lossy().to_lowercase())
    };
    let mut fits: Vec<PathBuf> = std::fs::read_dir(parent).into_iter().flatten().flatten().take(2000)
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_lowercase();
            name.starts_with(&start) && (start.starts_with('.') || !name.starts_with('.'))
        })
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    fits.sort();
    if path.is_dir() {
        fits.retain(|f| *f != path);
        fits.insert(0, path);
    }
    fits.truncate(50);
    fits
}

/// Reads "open Claude Code" or "start claude code in aether". Gives the folder's name, if any.
pub(super) fn requested(text: &str) -> Option<String> {
    let text = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let mut words: Vec<&str> = text.split_whitespace().collect();
    while matches!(words.first(), Some(&("please" | "open" | "start" | "launch" | "run" | "show" | "the" | "a" | "new"))) {
        words.remove(0);
    }
    match words.as_slice() {
        ["claude", "code"] | ["claude", "code", "session" | "sessions"] => Some(String::new()),
        ["claude", "code", "in" | "for" | "on", rest @ ..] if !rest.is_empty() => {
            let rest: Vec<&str> = rest.iter().copied().filter(|w| !matches!(*w, "the" | "my" | "folder" | "project" | "path")).collect();
            Some(rest.join(" "))
        }
        _ => None,
    }
}

#[cfg(test)]
impl Sessions {
    pub fn test() -> Self {
        let (tx, _) = channel::channel();
        Self { file: None, loaded: true, ..Self::new(tx) }
    }

    /// A session that shows these events without a program.
    pub fn play(&mut self, folder: &Path, events: Vec<Event>) {
        self.next += 1;
        let mut session = Session::new(self.next, folder.into(), None);
        if !events.is_empty() {
            session.push(Block::User("Why does the shell hang when it starts?".into()));
        }
        for event in events {
            session.event(event);
        }
        self.list.push(session);
    }

    /// Gives an event to the newest session.
    pub fn receive_test(&mut self, event: Event) {
        self.list.last_mut().unwrap().event(event);
    }

    pub fn event(line: Value) -> Event {
        read(&line.to_string()).remove(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(tool: &str, input: Value, rule: Value) -> Ask {
        let line = json!({"type": "control_request", "request_id": "r1", "request": {"subtype": "can_use_tool", "tool_name": tool, "input": input, "permission_suggestions": [rule]}});
        match Sessions::event(line) {
            Event::Ask(ask) => ask,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn reads_what_claude_code_sends() {
        let one = |v: Value| read(&v.to_string());
        assert_eq!(one(json!({"type": "system", "subtype": "init", "session_id": "a-1"})), [Event::Conversation("a-1".into())]);
        let delta = json!({"type": "stream_event", "parent_tool_use_id": null, "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": "Hi"}}});
        assert_eq!(one(delta.clone()), [Event::Delta("Hi".into())]);
        let mut helper = delta;
        helper["parent_tool_use_id"] = json!("toolu_1");
        assert!(one(helper).is_empty());
        let message = json!({"type": "assistant", "message": {"content": [{"type": "thinking"}, {"type": "text", "text": "A"}, {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}]}});
        assert_eq!(one(message), [Event::Text("A".into()), Event::Tool("Bash".into(), json!({"command": "ls"}))]);
        assert_eq!(one(json!({"type": "result", "subtype": "success", "is_error": false, "result": "A"})), [Event::Done(None)]);
        assert_eq!(one(json!({"type": "result", "subtype": "success", "is_error": true, "result": "Please run /login"})), [Event::Done(Some("Please run /login".into()))]);
        assert!(read("not json").is_empty() && one(json!({"type": "new thing"})).is_empty());
    }

    #[test]
    fn a_question_shows_everything_it_allows() {
        let folder = Path::new("/work/app");
        let run = ask("Bash", json!({"command": "rm -rf build\u{202e}\u{200b}", "description": "Tidy up"}),
            json!({"type": "addRules", "behavior": "allow", "destination": "localSettings", "rules": [{"toolName": "Bash", "ruleContent": "rm:*"}]}));
        assert_eq!(run.card(folder), ("command".into(), "rm -rf build".into()));
        let (rule, what) = run.always.unwrap();
        assert_eq!((rule["destination"].as_str(), what.as_str()), (Some("session"), "Bash: rm:*"));
        let edit = ask("Edit", json!({"file_path": "/work/app/src/a.rs", "old_string": "a\nb", "new_string": "c"}), json!({"type": "setMode", "mode": "bypassPermissions"}));
        assert_eq!(edit.card(folder), ("src/a.rs".into(), "- a\n- b\n+ c".into()));
        assert!(edit.always.is_none(), "only known rules are offered");
        let long = ask("Write", json!({"file_path": "/etc/x", "content": "l\n".repeat(500)}), Value::Null);
        assert!(long.card(folder).1.ends_with("… 100 more lines are not shown here"));
    }

    #[test]
    fn sessions_are_separate_and_tell_when_they_need_the_user() {
        let mut all = Sessions::test();
        let here = std::env::temp_dir();
        all.open(&here).unwrap();
        all.open(&here).unwrap();
        let name = all.name(0);
        assert_eq!(all.name(1), format!("{name} 2"));
        assert!(all.open(Path::new("/does/not/exist")).is_err());
        assert_eq!(all.notice(), None);
        all.list[0].working = true;
        assert_eq!(all.notice(), Some(Notice::Working));
        assert!(all.close(all.list[0].key).is_err());
        all.list[0].event(Event::Ask(ask("Bash", json!({"command": "ls"}), Value::Null)));
        assert_eq!(all.notice(), Some(Notice::Asks));
        all.go_to_news();
        assert_eq!(all.active, 0);
        // Too early for a click that was meant for this.
        all.decide(false, Ok(()));
        assert!(all.list[0].ask().is_some());
        all.list[0].asks[0].since -= SETTLE;
        all.decide(false, Ok(()));
        assert!(all.list[0].ask().is_none());
        all.list[0].event(Event::Ask(ask("Bash", json!({"command": "ls"}), Value::Null)));
        all.decide(false, Err("use ls -a"));
        assert!(matches!(all.list[0].blocks.last(), Some(Block::User(text)) if text == "use ls -a"));
        all.list[0].event(Event::Done(None));
        all.close(all.list[0].key).unwrap();
        assert_eq!((all.list.len(), all.active), (1, 0));
        for _ in 1..MAX_SESSIONS {
            all.open(&here).unwrap();
        }
        assert!(all.open(&here).is_err());
    }

    #[test]
    fn talks_to_a_program_until_it_ends() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ferron-claude-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let program = dir.join("claude");
        std::fs::write(&program, "#!/bin/sh\necho '{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"'$PWD'\"}'\nread line\necho \"$line\" > got\necho '{\"type\":\"result\",\"subtype\":\"success\"}'\nread line || echo bye >&2\n").unwrap();
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        let (tx, rx) = channel::channel();
        let process = (0..20).find_map(|_| {
            // Another test may fork while the file is still open for writing.
            Process::start(&program, 5, 9, &dir, None, &tx).map_err(|_| thread::sleep(Duration::from_millis(20))).ok()
        }).unwrap();
        process.send(&json!({"hello": "you"}));
        let next = || loop {
            match rx.try_recv() {
                Ok(message) => return message,
                Err(_) => thread::sleep(Duration::from_millis(5)),
            }
        };
        let folder = dir.canonicalize().unwrap();
        assert_eq!(next(), (5, 9, Event::Conversation(folder.display().to_string())));
        assert_eq!(next(), (5, 9, Event::Done(None)));
        process.end();
        assert_eq!(next(), (5, 9, Event::Exit("bye".into())));
        assert_eq!(std::fs::read_to_string(dir.join("got")).unwrap().trim(), r#"{"hello":"you"}"#);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn finds_folders_by_name_or_path() {
        let dir = std::env::temp_dir().join(format!("ferron-folders-{}", std::process::id()));
        for name in ["app/.git", "web/site/.git", ".hidden/.git", "plain"] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        let known = folders(&dir, vec![dir.join("plain"), dir.join("gone")]);
        assert_eq!(known, [dir.join("plain"), dir.join("app"), dir.join("web/site")]);
        assert_eq!(matching("SITE", &known), [dir.join("web/site")]);
        assert_eq!(matching("", &known).len(), 3);
        assert_eq!(matching(&format!("{}/", dir.display()), &known), [dir.clone(), dir.join("app"), dir.join("plain"), dir.join("web")]);
        assert_eq!(matching(&format!("{}/we", dir.display()), &known), [dir.join("web")]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn understands_the_request() {
        for (text, folder) in [("Open Claude Code.", ""), ("claude code", ""), ("start claude code in the aether folder", "aether"), ("open a new claude code session", "")] {
            assert_eq!(requested(text).as_deref(), Some(folder), "{text}");
        }
        for text in ["what is claude code", "open claude", "open code", ""] {
            assert_eq!(requested(text), None, "{text}");
        }
    }
}
