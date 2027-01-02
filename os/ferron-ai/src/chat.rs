//! Session-only command chat. Replies describe observable desktop state.
#[path = "operations.rs"]
mod operations;
#[path="window_names.rs"]
mod window_names;
use crate::{
    desktop_commands::{self, CommandKind},
    live::{self, Command, Open},
    preview,
};
use ferron_ai::{Action, Desktop, Ferron, Mode, Result, Target, dispatch};
use ferron_ipc::{Action as Ipc, WorkspaceReferenceArg};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

const HELP: &str = "Try: Open an installed app by name · Open a new terminal · Switch to the other terminal · Switch to workspace 2 · How many apps are open? · Minimize it · Restore it · Make it fullscreen · Float this window. Try “tile all windows”, “float all windows”, “left left”, “right twice” or “scan Brave and explain”. Ask questions directly or say “Search the web for Rust tutorials”. Type forget to clear memory or exit to leave.";
const EXECUTE: Mode = Mode::Execute {
    confirmed_close: None,
};

/// A command that ran before its sentence was finished.
struct Started {
    /// The app or phrase, to notice when the text changed.
    key: String,
    before: Vec<u64>,
    fresh: bool,
    class: Option<String>,
    at: Instant,
    /// The requested tab and where the window went.
    tab: Option<(u8, u8)>,
    reply: String,
}

impl Started {
    fn launch(d: &mut impl Desktop, app: &str) -> Result<Self> {
        Self::start(d,app,false)
    }

    fn start(d: &mut impl Desktop, app: &str, fresh:bool) -> Result<Self> {
        let entry = d.apps()?.into_iter().find(|a| a.id==app).ok_or("That app is no longer installed.")?;
        let before = d.windows()?.iter().map(|w| w.id).collect();
        if fresh { d.launch_new(app)?; } else { d.launch(app)?; }
        Ok(Self { key: app.into(), fresh, class:entry.startup_wm_class, before, at: Instant::now(), tab: None, reply: String::new() })
    }

    fn copy(&self) -> Self {
        Self {
            key: self.key.clone(),
            before: self.before.clone(), fresh:self.fresh, class:self.class.clone(),
            at: self.at,
            tab: self.tab,
            reply: self.reply.clone(),
        }
    }

    fn wait(&self, d: &mut impl Desktop, limit: Duration) -> Result<Option<u64>> {
        loop {
            if let Some(window) = self.window(d, true)? {
                return Ok(Some(window.id));
            }
            if self.at.elapsed() >= limit {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    /// The window that belongs to this launch. Some apps only focus the one they have.
    fn window(&self, d: &mut impl Desktop, patient: bool) -> Result<Option<Target>> {
        let windows: Vec<_> = d.windows()?.into_iter().filter(|w| matches_app(&self.key, w) || self.class.as_deref().is_some_and(|class| matches_app(class,w))).collect();
        if let Some(new) = windows.iter().find(|w| !self.before.contains(&w.id)) {
            return Ok(Some(new.clone()));
        }
        if self.fresh || patient && self.at.elapsed() < Duration::from_millis(1500) {
            return Ok(None);
        }
        Ok(windows.into_iter().find(|w| w.focused))
    }
}

/// What the island shows while the user still types or speaks.
#[derive(Debug, Default, PartialEq, serde::Serialize)]
struct Live {
    status: Option<String>,
    /// The whole text is a known command, so Enter is not needed.
    complete: bool,
}

fn move_to(d: &mut impl Desktop, id: u64, tab: u8) -> Result<u8> {
    d.send(Ipc::MoveWindowToWorkspace {
        window_id: Some(id),
        reference: WorkspaceReferenceArg::Index(tab),
        focus: true,
    })?;
    Ok(d.tab(Some(id))?.unwrap_or(tab))
}

/// Ferron always has one empty tab at the end and uses it for higher numbers.
fn tab_name(asked: u8, got: u8) -> String {
    if asked == got { format!("tab {got}") } else { format!("tab {got}, the last one") }
}

#[derive(Default)]
struct Chat {
    started: Vec<Started>,
    /// The newest launch. Its window is looked up when "it" is used.
    recent: Option<Started>,
    name: Option<String>,
    last: Option<u64>,
    choices: Vec<(String, bool)>,
    pending_scan: Option<((crate::config::Config, bool), String)>,
    conversation: crate::conversation::Conversation,
    plugins: crate::plugins::Plugins,
}

fn matches_app(app: &str, w: &Target) -> bool {
    let id = app.trim_end_matches(".desktop");
    let alias = match id {
        "org.mozilla.firefox" => "firefox",
        "vscode" => "code",
        "rustyfiles" => "com.rustyfiles.linux",
        "ferron-settings-cpui" => "ferron-settings",
        _ => id,
    };
    w.app_id
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(id) || v.eq_ignore_ascii_case(alias))
}

#[cfg(test)]
fn named_focus(name:&str, windows:&[Target])->Result<Action>{
    window_names::choose(name,windows,&[],None).map(|id|Action::Focus{id})
}

fn follow_up(text: &str, last: Option<u64>) -> Result<Option<Action>> {
    let command = match text {
        "make it fullscreen" | "make it full screen" => "fullscreen it",
        "restore it" | "focus it" | "bring it back" => {
            return last
                .map(|id| Some(Action::Focus { id }))
                .ok_or("Which window? Open an app first.".into());
        }
        "exit fullscreen for it" => {
            return last
                .map(|id| Some(Action::Fullscreen { id, enabled: false }))
                .ok_or("Which window? Open an app first.".into());
        }
        other => other,
    };
    if let Some(verb) = command.strip_suffix(" it") {
        let phrase = format!("{verb} this window");
        if preview::window_action(&phrase, 0).is_some() {
            return Ok(preview::window_action(
                &phrase,
                last.ok_or("Which window? Open an app first.")?,
            ));
        }
    }
    Ok(None)
}

fn describe(action: &Action, ws:&[Target], apps:&[ferron_ai::App]) -> String {
    let label=|id:&u64|ws.iter().find(|w|w.id==*id).map(|w|window_names::label(w,apps)).unwrap_or_else(||"that window".into());
    use Action::*;
    match action {
        Open { app } => format!("open {}",apps.iter().find(|a|a.id==*app).map_or("that app",|a|a.name.as_str())),
        Focus { id } => format!("focus {}",label(id)),
        Close { id } => format!("close {}",label(id)),
        Minimize { id } => format!("minimize {}",label(id)),
        Maximize { id, enabled } => format!(
            "{verb} {name}", name=label(id), verb=
            if *enabled { "maximize" } else { "unmaximize" }
        ),
        Fullscreen { id, enabled } => format!(
            "{verb} fullscreen for {name}", name=label(id), verb=
            if *enabled { "enable" } else { "disable" }
        ),
        Floating { id, enabled } => {
            format!("{verb} {name}", name=label(id), verb= if *enabled { "float" } else { "tile" })
        }
        Split { left, right } => format!("tile {} to the left of {}",label(left),label(right)),
        Volume { percent } => format!("set volume to {percent}%"),
        Brightness { percent } => format!("set brightness to {percent}%"),
    }
}
// Only clear conversational turns may cross the provider boundary.
// Ambiguous commands stay local even when the user phrases them as questions.
fn conversational(cmd: &str) -> bool {
    let words: Vec<_> = cmd
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .collect();
    // These are technical terms, even though they include command keywords.
    if matches!(
        cmd.trim_end_matches('?'),
        "what is a window manager" | "what is open source" | "what is a desktop environment"
    ) {
        return true;
    }
    if words.iter().any(|w| {
        matches!(
            *w,
            "open"
                | "launch"
                | "start"
                | "close"
                | "quit"
                | "run"
                | "focus"
                | "minimize"
                | "minimise"
                | "restore"
                | "maximize"
                | "maximise"
                | "unmaximize"
                | "fullscreen"
                | "tile"
                | "split"
                | "float"
                | "move"
                | "resize"
                | "switch"
                | "volume"
                | "brightness"
                | "mute"
                | "shutdown"
                | "restart"
                | "delete"
                | "install"
                | "window"
                | "windows"
                | "desktop"
                | "screen"
                | "password"
                | "clipboard"
                | "cancel"
                | "stop"
                | "oen"
                | "pen"
                | "opne"
                | "unlock"
                | "lock"
                | "send"
                | "save"
                | "click"
                | "type"
                | "set"
                | "enable"
                | "disable"
                | "turn"
                | "apps"
        )
    }) {
        return false;
    }
    matches!(
        words.first().copied(),
        Some(
            "what"
                | "what's"
                | "who"
                | "who's"
                | "where"
                | "when"
                | "why"
                | "how"
                | "which"
                | "is"
                | "are"
                | "does"
                | "do"
                | "explain"
                | "tell"
                | "describe"
                | "write"
                | "summarize"
                | "calculate"
                | "solve"
                | "define"
                | "analyze"
                | "analyse"
                | "compare"
                | "translate"
                | "give"
                | "elaborate"
                | "continue"
        )
    ) || [
        "can you explain ",
        "could you explain ",
        "can you tell ",
        "could you tell ",
        "can you write ",
        "please explain ",
        "can you solve ",
        "can you compare ",
        "can you calculate ",
        "help me ",
        "can you help ",
        "could you help ",
        "can you describe ",
        "can you summarize ",
        "can you give ",
        "please tell ",
        "more details",
        "go on",
    ]
    .iter()
    .any(|p| cmd.starts_with(p))
}

impl Chat {
    /// Runs the commands that are already clear in an unfinished text.
    fn live(&mut self, d: &mut impl Desktop, text: &str, idle: bool) -> Result<Live> {
        let mut live = Live::default();
        if operations::defer(text) { return Ok(live); }
        let clauses = live::clauses(text);
        if clauses.is_empty() || self.pending_scan.is_some() {
            self.started.clear();
            return Ok(live);
        }
        let apps = d.apps()?;
        let mut waiting = false;
        for (i, clause) in clauses.iter().enumerate() {
            // Nothing can be added to this command anymore.
            let settled = idle || i + 1 < clauses.len();
            let Some(command) = live::parse(&apps, clause) else {
                // Commands such as "minimize it" run with the finished text.
                let phrase = clause.join(" ");
                waiting = true;
                if idle && follow_up(&phrase, Some(0)).is_ok_and(|a| a.is_some()) {
                    continue;
                }
                return Ok(live);
            };
            let key = match &command {
                Command::Open(open) => open.id.clone(),
                _ => clause.join(" "),
            };
            let ready = match &command {
                Command::Open(open) => settled || !open.ambiguous,
                Command::Window(_) => true,
                Command::Tab(_) => settled,
                // Needs the window of an earlier command.
                Command::Move { .. } => false,
            };
            if waiting || !ready {
                if !idle {
                    return Ok(live);
                }
                waiting = true;
                continue;
            }
            let known = self.started.get(i).is_some_and(|s| s.key == key);
            if !known {
                self.started.truncate(i);
                let started = match &command {
                    Command::Open(open) => {
                        live.status = Some(format!("Opening {}…", open.name));
                        Started::start(d, &open.id, open.fresh)?
                    }
                    _ => {
                        let reply = self.step(d, i, &command, clause)?;
                        live.status = Some(reply.clone());
                        Started { key, fresh:false, class:None, before: Vec::new(), at: Instant::now(), tab: None, reply }
                    }
                };
                self.started.push(started);
            }
            if let Command::Open(open) = &command {
                let started = &mut self.started[i];
                if let Some(tab) = open.tab.filter(|tab| started.tab.is_none_or(|(asked, _)| asked != *tab))
                    && let Some(window) = started.window(d, true)?
                {
                    let got = move_to(d, window.id, tab)?;
                    started.tab = Some((tab, got));
                    live.status = Some(format!("{} is in {}.", open.name, tab_name(tab, got)));
                }
                if !open.complete {
                    return Ok(live);
                }
            }
        }
        live.complete = idle;
        Ok(live)
    }

    /// Finds the window that "it" means.
    fn find_last(&mut self, d: &mut impl Desktop) -> Result<()> {
        if let Some(recent) = self.recent.take() {
            self.last = recent.wait(d, Duration::from_secs(5))?;
        }
        Ok(())
    }

    /// Waits for the window of a launched app and moves it if asked.
    fn opened(
        &mut self,
        d: &mut impl Desktop,
        app: &str,
        name: &str,
        tab: Option<u8>,
        started: &Started,
    ) -> Result<String> {
        debug_assert_eq!(app, started.key);
        self.last = None;
        self.recent = None;
        let Some(tab) = tab else {
            // Don't hold up the next command until the app is ready.
            self.recent = Some(started.copy());
            return Ok(if started.fresh {format!("Requested a new {name} window.")} else {format!("Opening {name}.")});
        };
        // Large apps need a while, and moving needs their window.
        let Some(id) = started.wait(d, Duration::from_secs(12))? else {
            return Ok(format!("I requested {name}, but its window didn't appear in time to move it."));
        };
        self.last = Some(id);
        let got = match started.tab {
            Some((asked, got)) if asked == tab => got,
            _ => move_to(d, id, tab)?,
        };
        Ok(format!("{name} is open in {}.", tab_name(tab, got)))
    }

    fn step(&mut self, d: &mut impl Desktop, i: usize, command: &Command, clause: &[String]) -> Result<String> {
        match command {
            Command::Open(Open { id, name, tab, fresh, .. }) => {
                let started = match self.started.get(i) {
                    Some(s) if s.key == *id && (!*fresh || s.fresh || s.window(d,false)?.is_some_and(|w| !s.before.contains(&w.id))) => s.copy(),
                    _ => Started::start(d, id, *fresh)?,
                };
                self.opened(d, id, name, *tab, &started)
            }
            Command::Tab(tab) => {
                d.send(Ipc::FocusWorkspace { reference: WorkspaceReferenceArg::Index(*tab) })?;
                let got = d.tab(None)?.unwrap_or(*tab);
                self.last = None;
                self.recent = None;
                let label = tab_name(*tab, got);
                let label = if clause.iter().any(|w|w=="tab"){label}else{label.replace("tab","workspace")};
                Ok(format!("Switched to {label}."))
            }
            Command::Move { it, tab } => {
                if *it {
                    self.find_last(d)?;
                }
                let focused = d.windows()?.iter().find(|w| w.focused).map(|w| w.id);
                let id = if *it { self.last.or(focused) } else { focused }.ok_or("No focused window.")?;
                let got = move_to(d, id, *tab)?;
                self.last = Some(id);
                Ok(format!("Moved the window to {}.", tab_name(*tab, got)))
            }
            Command::Window(_) => self.turn(d, &clause.join(" ")),
        }
    }

    /// Answers a finished text. Commands that already ran are not repeated.
    fn answer(&mut self, d: &mut impl Desktop, text: &str) -> Result<String> {
        if let Some(reply) = self.plugins.answer(text) {
            self.started.clear();
            self.pending_scan = None;
            self.choices.clear();
            return Ok(reply);
        }
        let choices = std::mem::take(&mut self.choices);
        if !choices.is_empty() {
            let index = match text.trim().to_lowercase().trim_end_matches(['.', '!']) {
                "first" | "the first one" | "first one" => Some(1),
                "second" | "the second one" | "second one" => Some(2),
                "third" | "the third one" | "third one" => Some(3),
                n => n.parse::<usize>().ok(),
            };
            if let Some(i) = index {
                let (id, fresh) = i.checked_sub(1).and_then(|i| choices.get(i)).ok_or("Choose a number from the list.")?;
                let app = d.apps()?.into_iter().find(|a| a.id==*id).ok_or("That app is no longer installed.")?;
                let started = Started::start(d,id,*fresh)?;
                return self.opened(d,id,&app.name,None,&started);
            }
        }
        if let Some(operation) = operations::parse(text) {
            self.pending_scan = None;
            let started = std::mem::take(&mut self.started);
            return self.operation(d, operation, started);
        }
        let clauses = live::clauses(text);
        let apps = if clauses.is_empty() || self.pending_scan.is_some() { Vec::new() } else { d.apps()? };
        let first = clauses.first().and_then(|c| live::parse(&apps, c));
        let ran = !self.started.is_empty();
        let ours = match &first {
            Some(Command::Open(open)) => open.complete || ran,
            Some(Command::Window(_)) => clauses.len() > 1 || ran,
            Some(_) => true,
            None => false,
        };
        if !ours {
            self.started.clear();
            return self.turn(d, text);
        }
        let mut replies = Vec::new();
        for (i, clause) in clauses.iter().enumerate() {
            let phrase = clause.join(" ");
            let result = match live::parse(&apps, clause) {
                Some(Command::Open(open)) if open.complete || self.started.get(i).is_some_and(|s| s.key == open.id) => {
                    self.step(d, i, &Command::Open(open), clause)
                }
                Some(Command::Open(_)) | None => self.turn(d, &phrase),
                Some(command) => match self.started.get(i) {
                    Some(s) if s.key == phrase => Ok(s.reply.clone()),
                    _ => self.step(d, i, &command, clause),
                },
            };
            match result {
                Ok(reply) => replies.push(reply),
                Err(error) => {
                    // Later commands may depend on this one.
                    replies.push(error);
                    break;
                }
            }
        }
        self.started.clear();
        Ok(replies.join(" "))
    }

    fn turn(&mut self, d: &mut impl Desktop, text: &str) -> Result<String> {
        // Keep legacy /ask text-only. Stripping it must never turn a question into an action.
        let legacy = text == "/ask" || text.starts_with("/ask ");
        let text = if legacy { text[4..].trim() } else { text };
        if let Some((provider, ocr)) = self.pending_scan.take() {
            if !legacy && matches!(text.trim().to_ascii_lowercase().as_str(), "yes" | "send") {
                return crate::conversation::explain_scan(provider, &ocr);
            }
            if matches!(
                text.trim().to_ascii_lowercase().as_str(),
                "no" | "cancel" | "stop"
            ) {
                return Ok("Scan discarded. Nothing sent.".into());
            }
        }
        if let Some(url) = crate::browser::direct(text) {
            let page=crate::browser::read(url)?;
            let answer=crate::browser::explain("Explain the content of this page.", &format!("[1] {page}"))?;
            return Ok(format!("{answer}\n[1] {url}"));
        }
        if let Some(query) = crate::search::query(text) {
            return crate::search::search(query);
        }
        let normalized = text
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase()
            .replace('’', "'");
        let cmd = normalized.trim_end_matches(['.', '!']);
        let greeting = cmd
            .split_once(' ')
            .filter(|(first, _)| {
                matches!(first.trim_end_matches(','), "helo" | "hello" | "hi" | "hey")
            })
            .map_or(cmd, |(_, rest)| rest);
        let plain = greeting.trim_end_matches('?');
        for prefix in ["my name is ", "call me ", "you can call me "] {
            if let Some(name) = plain.strip_prefix(prefix) {
                if name.chars().count() > 64
                    || name.split_whitespace().count() > 5
                    || !name
                        .chars()
                        .all(|c| c.is_alphabetic() || matches!(c, ' ' | '’' | '\'' | '-'))
                    || !name.chars().any(char::is_alphabetic)
                    || name.split_whitespace().any(|s| matches!(s, "and" | "then"))
                {
                    return Ok("What name should I use? Try “Call me Jegan”.".into());
                }
                let name = name
                    .split_whitespace()
                    .map(|word| {
                        let mut chars = word.chars();
                        let first = chars.next().unwrap();
                        format!("{}{}", first.to_uppercase(), chars.as_str())
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                self.name = Some(name.clone());
                return Ok(format!(
                    "Nice to meet you, {name}. I’ll remember your name in this chat."
                ));
            }
        }
        match plain {
            "what is my name"|"whats my name"|"what's my name"|"who am i"|"do you remember my name"|"do you know my name" =>
                return Ok(self.name.as_ref().map_or_else(||"You haven’t told me your name in this chat yet.".into(),|name|format!("Your name is {name}."))),
            "forget my name" => { self.name=None;return Ok("I’ve forgotten your name.".into()); }
            "help" => return Ok(HELP.into()),
            "help me" | "can you help me" | "could you help me" | "can you help" | "please help me" | "i need help" => return Ok("Of course. What would you like to do? I can explain a topic, scan an app, or arrange your windows.".into()),
            "hi" | "hey" | "hello" | "helo" | "hi ferron" | "hello ferron" => {
                if let Some(name)=&self.name{return Ok(format!("Hi, {name}! What can I help you with?"));}
                return Ok("Hi! What can I help you with?".into());
            }
            "how are you" => return Ok("I'm ready to help. What would you like to do?".into()),
            "thanks" | "thank you" => return Ok("You're welcome!".into()),
            "what can you do" | "what can you do for me" | "what are your capabilities" | "how can you help me" | "what can you help me with" =>
                return Ok("I can open apps, list windows, minimize or restore them, and switch between tiled, floating and fullscreen modes. Try “Open Firefox”, then “Minimize it”.".into()),
            "what model are you using" | "which model are you using" => return crate::conversation::description(),
            "who are you" | "whats your name" | "what is your name" | "what's your name" =>
                return Ok("I'm Aether, Ferron's desktop assistant.".into()),
            "how do i open an app" | "how do i open apps" =>
                return Ok("Say “Open” followed by the app name, for example “Open Firefox”.".into()),
            "cancel" | "stop" => return Ok("No action pending.".into()),
            "forget" => {
                self.name = None;
                self.last = None;
                self.recent = None;
                self.conversation = Default::default();
                return Ok("Cleared this session's conversation and window reference.".into());
            }
            "windows"
            | "list windows"
            | "what apps are open"
            | "what applications are running"
            | "what's open"
            | "what windows are open" => {
                let ws = d.windows()?;
                if ws.is_empty() {
                    return Ok("No windows are open.".into());
                }
                return Ok(window_names::summary(&ws,&d.apps()?,true));
            }
            _ => {}
        }
        if let Some(("pen" | "oen" | "opne", name)) = cmd.split_once(' ') {
            return Ok(format!("Did you mean “open {name}”?"));
        }
        let polite = ["can you ", "could you ", "would you "]
            .iter()
            .find_map(|prefix| cmd.strip_prefix(prefix));
        let phrase = polite.map(|s| s.trim_end_matches('?')).unwrap_or(cmd);
        let phrase = phrase.strip_prefix("please ").unwrap_or(phrase);
        let phrase = phrase.strip_suffix(" please").unwrap_or(phrase);
        let question = phrase.trim_end_matches('?');
        if !legacy && window_names::inventory(question) {
            return Ok(window_names::summary(&d.windows()?, &d.apps()?, !question.contains("how many") && !question.starts_with("count ")));
        }
        if !legacy && let Some(command) = desktop_commands::parse(phrase) {
            match command {
                CommandKind::Direction { right, steps } => {
                    let (id, message) = desktop_commands::direction(d, right, steps)?;
                    self.last = Some(id);
                    return Ok(message);
                }
                CommandKind::Layout(floating) => return desktop_commands::layout(d, floating),
                CommandKind::Scan(name) => {
                    let ws = d.windows()?;
                    let apps=d.apps()?;
                    let id = window_names::choose(name,&ws,&apps,self.last)?;
                    let label=window_names::label(ws.iter().find(|w|w.id==id).ok_or("Window closed.")?,&apps);
                    if ws.iter().any(|w| w.id == id && w.minimized) {
                        return Err("Restore that window before scanning.".into());
                    }
                    let provider = crate::conversation::current()?;
                    let text = desktop_commands::ocr(id)?;
                    if provider.0.custom {
                        let host = reqwest::Url::parse(&provider.0.endpoint)
                            .ok()
                            .and_then(|u| u.host_str().map(str::to_owned))
                            .ok_or("Invalid API endpoint.")?;
                        let question = format!(
                            "Send {} characters of OCR text from {label} to {} at {host}? Type yes or no.",
                            text.chars().count(),
                            provider.0.model
                        );
                        self.pending_scan = Some((provider, text));
                        return Ok(question);
                    }
                    return crate::conversation::explain_scan(provider, &text);
                }
            }
        }
        if conversational(greeting) && window_names::focus_query(phrase).is_none() {
            return self.conversation.ask(text);
        }
        if legacy {
            return Ok("I kept that local. Type the desktop command directly to use it.".into());
        }
        let phrase = match phrase {
            "make this window full screen" | "make this window fullscreen" => {
                "fullscreen this window"
            }
            "make it fullscreen" | "make it full screen" => "fullscreen it",
            other => other,
        };
        if phrase.split(' ').any(|word| word == "it") {
            self.find_last(d)?;
        }
        let action = if let Some(a) = follow_up(phrase, self.last)? {
            a
        } else if let Some(name) = window_names::focus_query(phrase) {
            let windows = d.windows()?;
            let apps = d.apps()?;
            Action::Focus { id: window_names::choose(name, &windows, &apps, self.last)? }
        } else if let Some(("open"|"launch"|"start"|"run",name))=phrase.split_once(' ') {
            let name = name.strip_prefix("a ").or_else(|| name.strip_prefix("the ")).unwrap_or(name);
            let fresh = ["new ", "another ", "fresh "].iter().find_map(|p|name.strip_prefix(p));
            let key = live::squash(fresh.unwrap_or(name));
            let matches:Vec<_> = d.apps()?.into_iter().filter(|a|live::squash(&a.name)==key
                || key=="terminal" && a.categories.iter().any(|c|c=="TerminalEmulator")).collect();
            if matches.len()>1 {
                let mut reply = String::from("Which app should I open? Reply with its number.");
                for (i,app) in matches.into_iter().enumerate() {
                    reply.push_str(&format!("\n{}. {} ({})",i+1,app.name,app.id.trim_end_matches(".desktop")));
                    self.choices.push((app.id, fresh.is_some()));
                }
                return Ok(reply);
            }
            return Ok(format!("I couldn't match “{name}” to an installed app. Try its launcher name."));
        } else if let Some(a) = preview::native(d, phrase)? {
            a
        } else {
            if text.contains('?')
                || matches!(
                    cmd.split_whitespace().next(),
                    Some("what" | "why" | "how" | "who" | "when" | "where")
                )
            {
                return Ok("I couldn't identify a desktop action. Type help for examples.".into());
            }
            if !preview::looks_like_command(phrase) {
                return Ok(
                    "I’m not sure what you mean. Ask a question or type help for desktop commands."
                        .into(),
                );
            }
            let proposal = preview::propose(d, text)
                .map_err(|_| "I couldn't match that to a command. Type help for examples.")?;
            return Ok(format!(
                "Preview only. I would {}. Nothing was changed.",
                describe(&proposal,&d.windows()?,&d.apps()?)
            ));
        };
        self.last = None;
        self.recent = None;
        if let Action::Open { app } = action {
            let name = d
                .apps()?
                .into_iter()
                .find(|a| a.id == app)
                .ok_or("App is no longer installed.")?
                .name;
            let started = Started::launch(d, &app)?;
            return self.opened(d, &app, &name, None, &started);
        }
        let id = match &action {
            Action::Focus { id }
            | Action::Minimize { id }
            | Action::Maximize { id, .. }
            | Action::Fullscreen { id, .. }
            | Action::Floating { id, .. } => *id,
            _ => return Err("That action isn't enabled in chat.".into()),
        };
        let action = dispatch(d, action, EXECUTE)?;
        let apps = d.apps().unwrap_or_default();
        let start = Instant::now();
        loop {
            let ws = d.windows()?;
            let w = ws
                .iter()
                .find(|w| w.id == id)
                .ok_or("That window is no longer open.")?;
            let name = window_names::label(w,&apps);
            let reply = match action {
                Action::Focus { .. } if w.focused && !w.minimized => {
                    Some(format!("Focused {name}."))
                }
                Action::Minimize { .. } if w.minimized => Some(format!("Minimized {name}.")),
                Action::Floating { enabled, .. } if w.floating == enabled => Some(format!(
                    "{name} is {}.",
                    if enabled { "floating" } else { "tiled" }
                )),
                // Ferron IPC doesn't expose these state flags.
                Action::Maximize { .. } | Action::Fullscreen { .. } => Some(format!(
                    "Requested to {}.",
                    describe(&action,&ws,&apps)
                )),
                _ => None,
            };
            if let Some(reply) = reply {
                self.last = Some(id);
                return Ok(reply);
            }
            if start.elapsed() >= Duration::from_secs(1) {
                return Ok(format!(
                    "I couldn't verify the request to {}.",
                    describe(&action,&ws,&apps)
                ));
            }
            std::thread::sleep(Duration::from_millis(40));
        }
    }
}

pub fn run() -> io::Result<()> {
    let mut chat = Chat::default();
    let mut desktop = Ferron::default();
    let mut lines = io::stdin().lock().lines();
    println!("Ferron: Hi! Desktop commands run locally. Type help for examples.");
    println!(
        "Ferron: {}",
        crate::conversation::description().unwrap_or_else(|e| e)
    );
    loop {
        print!("You: ");
        io::stdout().flush()?;
        let Some(line) = lines.next() else { break };
        let line = line?;
        let text = line.trim();
        if text.is_empty() {
            continue;
        }
        if matches!(
            text.to_ascii_lowercase().as_str(),
            "quit" | "exit" | "/exit"
        ) {
            break;
        }
        let reply = chat.answer(&mut desktop, text).unwrap_or_else(|e| e);
        println!(
            "Ferron: {}",
            reply.replace(|c: char| c.is_control() && c != '\n', " ")
        );
    }
    Ok(())
}

/// One conversation for the Dynamic Island: a JSON string per line in, a JSON string per line out.
/// `{"live": TEXT, "idle": BOOL}` is an unfinished text and is answered with a `Live` object.
/// It never leaves this computer.
pub fn serve() -> io::Result<()> {
    serve_lines(&mut Ferron::default(), io::stdin().lock(), io::stdout())
}

fn serve_lines(d: &mut impl Desktop, input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut chat = Chat::default();
    for line in input.lines() {
        let request: serde_json::Value = serde_json::from_str(&line?).unwrap_or_default();
        if let Some(text) = request["live"].as_str() {
            let live = chat
                .live(d, text, request["idle"] == true)
                .unwrap_or_else(|error| Live { status: Some(error), complete: false });
            writeln!(output, "{}", serde_json::to_string(&live)?)?;
            output.flush()?;
            continue;
        }
        let reply = match request.as_str() {
            Some(text) => chat.answer(d, text.trim()).unwrap_or_else(|e| e),
            None => "Invalid request.".into(),
        };
        let reply = reply.replace(|c: char| c.is_control() && c != '\n', " ");
        writeln!(output, "{}", serde_json::to_string(&reply)?)?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn routes_questions_without_sending_commands() {
        for q in [
            "explain rust",
            "what is pyhton",
            "can you help me understand python",
            "what is a window manager?",
            "solve 45 + 26",
            "can you compare rust and c?",
            "what is rust?",
            "can you explain gravity?",
            "tell me more",
        ] {
            assert!(conversational(q));
        }
        for q in [
            "open firefox",
            "can you open firefox?",
            "could you close it",
            "what windows are open?",
            "what is my password?",
            "make it fullscreen",
            "minimize it",
            "what is rust and open firefox",
        ] {
            assert!(!conversational(q));
        }
    }
    #[test]
    fn friendly_local_replies() {
        let mut chat = Chat::default();
        let mut desktop = Ferron::default();
        for (input, expected) in [
            ("Hi!", "Hi!"),
            ("can you help me", "Of course"),
            ("can you help me?", "Of course"),
            ("help me", "Of course"),
            ("please help me?", "Of course"),
            ("random words", "I’m not sure"),
            ("helo what is your name", "I'm Aether"),
            ("how are you?", "I'm ready"),
            ("oen firefox", "Did you mean"),
            ("what can you do?", "I can open apps"),
            ("/ask what can you do", "I can open apps"),
            ("/ask open Firefox", "I kept that local"),
            ("my name is jegan", "Nice to meet you, Jegan."),
            ("what is my name?", "Your name is Jegan."),
            ("whats my name?", "Your name is Jegan."),
            ("hi", "Hi, Jegan!"),
            ("forget", "Cleared"),
            ("what's my name?", "You haven’t"),
        ] {
            assert!(
                chat.turn(&mut desktop, input)
                    .unwrap()
                    .starts_with(expected)
            );
        }
    }
    #[test]
    fn serve_answers_each_line_and_remembers() {
        let input = b"\"call me sam\"\nnot json\n\"who am i?\"\n\"help\"\n";
        let mut output = Vec::new();
        serve_lines(&mut Ferron::default(), &input[..], &mut output).unwrap();
        let replies: Vec<String> = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[1], "Invalid request.");
        assert_eq!(replies[2], "Your name is Sam.");
    }
    /// Opens a window for every launch.
    #[derive(Default)]
    struct Fake {
        windows: Vec<Target>,
        events: Vec<String>,
    }
    #[test]
    fn monitor_commands_use_real_output_names() {
        let (mut chat,mut d)=(Chat::default(),Fake::default());
        chat.answer(&mut d,"open second screen").unwrap();
        assert!(d.events[0].contains("DP-1"));
        chat.live(&mut d,"open vscode",false).unwrap();
        chat.answer(&mut d,"open VS Code on monitor 2").unwrap();
        assert_eq!(d.events.iter().filter(|s|s.starts_with("open ")).count(),1);
        assert!(d.events.last().unwrap().contains("DP-1"));
        chat.answer(&mut d,"move this window to monitor 1").unwrap();
        assert!(d.events.last().unwrap().contains("eDP-1"));
        assert!(chat.answer(&mut d,"open Firefox on monitor 3").is_err());
        assert_eq!(d.windows.len(),1);
        for input in ["reboot","shut down","go to terminal go to folder aether in terminal and type codex"] {
            assert_eq!(chat.live(&mut d,input,true).unwrap(),Live::default());
        }
    }

    impl Desktop for Fake {
        fn outputs(&mut self) -> Result<Vec<String>> { Ok(vec!["eDP-1".into(),"DP-1".into()]) }
        fn windows(&mut self) -> Result<Vec<Target>> {
            Ok(self.windows.clone())
        }
        fn apps(&mut self) -> Result<Vec<ferron_ai::App>> {
            Ok([("vscode", "Visual Studio Code"), ("org.mozilla.firefox", "Firefox"), ("io.example.Orbit", "Orbit Sketch"), ("Alacritty", "Terminal")]
                .map(|(id, name)| ferron_ai::App { id: format!("{id}.desktop"), name: name.into(), ..Default::default() })
                .into())
        }
        fn send(&mut self, action: Ipc) -> Result<()> {
            self.events.push(match action {
                Ipc::MoveWindowToWorkspace { window_id, reference, .. } => format!("move {window_id:?} {reference:?}"),
                Ipc::FocusWindow { id } => {
                    for w in &mut self.windows { w.focused = w.id==id; }
                    format!("focus {id}")
                }
                Ipc::MinimizeWindow { id } => {
                    self.windows.iter_mut().find(|w| w.id == id).unwrap().minimized = true;
                    format!("minimize {id}")
                }
                other => format!("{other:?}"),
            });
            Ok(())
        }
        fn launch_new(&mut self, id:&str) -> Result<()> {
            self.events.push("new".into());
            self.launch(id)
        }
        fn launch(&mut self, id: &str) -> Result<()> {
            self.events.push(format!("open {id}"));
            for w in &mut self.windows {
                w.focused = false;
            }
            self.windows.push(Target {
                id: self.windows.len() as u64 + 1,
                app_id: Some(match id { "vscode.desktop"=>"code", "org.mozilla.firefox.desktop"=>"firefox", other=>other.trim_end_matches(".desktop") }.into()),
                title: None,
                workspace: Some(1),
                focused: true,
                minimized: false,
                floating: false,
                column: Some(1),
            });
            Ok(())
        }
        fn volume(&mut self, _: u8) -> Result<()> {
            unreachable!()
        }
        fn brightness(&mut self, _: u8) -> Result<()> {
            unreachable!()
        }
    }

    #[test]
    fn acts_while_the_sentence_is_still_coming() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for text in ["o", "open", "open the vsco"] {
            assert_eq!(chat.live(&mut d, text, false).unwrap(), Live::default());
        }
        assert!(d.events.is_empty());
        let live = chat.live(&mut d, "open the vscode", false).unwrap();
        assert_eq!((live.status.as_deref(), live.complete), (Some("Opening Visual Studio Code…"), false));
        assert_eq!(d.events, ["open vscode.desktop"]);
        for text in ["open the vscode ", "open the vscode in", "Open the VS Code in tab"] {
            assert!(!chat.live(&mut d, text, true).unwrap().complete || text.ends_with(' '));
        }
        chat.live(&mut d, "open the vscode in tab 2", false).unwrap();
        assert!(chat.live(&mut d, "open the vscode in tab 2", true).unwrap().complete);
        let reply = chat.answer(&mut d, "Open the VS Code in tab 2.").unwrap();
        assert_eq!(reply, "Visual Studio Code is open in tab 2.");
        assert_eq!(d.events, ["open vscode.desktop", "move Some(1) Index(2)"]);
        // The same request again is a new one.
        chat.live(&mut d, "", false).unwrap();
        chat.live(&mut d, "open vscode", false).unwrap();
        assert_eq!(d.events.len(), 3);
    }

    #[test]
    fn a_tab_named_after_a_pause_moves_the_last_window() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.answer(&mut d, "open vscode").unwrap();
        assert!(chat.live(&mut d, "in tab 2", true).unwrap().complete);
        assert_eq!(chat.answer(&mut d, "In tab 2.").unwrap(), "Moved the window to tab 2.");
        assert_eq!(d.events, ["open vscode.desktop", "move Some(1) Index(2)"]);
    }

    #[test]
    fn several_commands_run_once_and_in_order() {
        let text = "open firefox and then open vscode and minimize it";
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for (end, _) in text.char_indices() {
            chat.live(&mut d, &text[..end], false).unwrap();
        }
        assert_eq!(d.events, ["open org.mozilla.firefox.desktop", "open vscode.desktop"]);
        assert!(chat.live(&mut d, text, true).unwrap().complete);
        let reply = chat.answer(&mut d, text).unwrap();
        assert_eq!(reply, "Opening Firefox. Opening Visual Studio Code. Minimized Visual Studio Code.");
        assert_eq!(d.events[2..], ["minimize 2"]);
    }

    #[test]
    fn apps_named_in_a_row_open_at_once() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        let start = Instant::now();
        chat.live(&mut d, "open vscode", false).unwrap();
        chat.live(&mut d, "open vscode open firefox", false).unwrap();
        assert_eq!(d.events, ["open vscode.desktop", "open org.mozilla.firefox.desktop"]);
        // Windows that never appear must not hold up the answer.
        d.windows.clear();
        let reply = chat.answer(&mut d, "Open VS Code. Open Firefox.").unwrap();
        assert_eq!(reply, "Opening Visual Studio Code. Opening Firefox.");
        assert!(d.events.len() == 2 && start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn questions_and_cancelled_commands_do_nothing_early() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for text in ["what is rust", "how do i open vscode", "don't open vscode", "close this window", "/ask open vscode"] {
            assert_eq!(chat.live(&mut d, text, true).unwrap(), Live::default(), "{text}");
        }
        assert!(d.events.is_empty());
    }

    #[test]
    fn live_lines_get_objects() {
        let input = b"{\"live\":\"open vscode\"}\n\"open vscode\"\n";
        let (mut output, mut d) = (Vec::new(), Fake::default());
        serve_lines(&mut d, &input[..], &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(lines[0], r#"{"status":"Opening Visual Studio Code…","complete":false}"#);
        assert_eq!(lines[1], r#""Opening Visual Studio Code.""#);
        assert_eq!(d.events.len(), 1);
    }

    #[test]
    fn catalog_windows_and_workspace_language() {
        let (mut chat,mut d)=(Chat::default(),Fake::default());
        chat.answer(&mut d,"open Orbit Sketch").unwrap();
        chat.answer(&mut d,"open terminal").unwrap();
        chat.answer(&mut d,"open new terminal").unwrap();
        assert_eq!(d.events,["open io.example.Orbit.desktop","open Alacritty.desktop","new","open Alacritty.desktop"]);
        d.windows[1].title=Some("Codex".into());
        d.windows[2].title=Some("btop".into());
        assert_eq!(chat.answer(&mut d,"how many apps are opened?").unwrap(),"2 apps are open across 3 windows.");
        assert!(chat.answer(&mut d,"the other one").unwrap().contains("Codex"));
        assert!(chat.answer(&mut d,"switch to the other terminal").unwrap().contains("btop"));
        assert!(chat.answer(&mut d,"focus Codex").unwrap().contains("Codex"));
        assert!(chat.answer(&mut d,"focus the second terminal").unwrap().contains("btop"));
        let list=chat.answer(&mut d,"what apps are open?").unwrap();
        assert!(list.contains("Terminal — Codex") && !list.contains('#'));
        for phrase in ["switching to 2 workspace","switch to the second workspace","workspace 2","go to 2nd desktop","take me to workspace two"] {
            assert_eq!(chat.answer(&mut d,phrase).unwrap(),"Switched to workspace 2.", "{phrase}");
        }
    }

    #[test]
    fn preview_uses_the_title_and_does_not_expose_the_id() {
        let mut d=Fake::default();
        d.launch("Alacritty.desktop").unwrap();
        d.windows[0].title=Some("btop".into());
        d.windows[0].id=57;
        let apps=d.apps().unwrap();
        assert_eq!(describe(&Action::Focus{id:57}, &d.windows,&apps),"focus Terminal — btop");
        let mut chat=Chat::default();
        let count=d.events.len();
        let response=chat.answer(&mut d,"open imaginaryapp").unwrap();
        assert!(!response.contains("Preview"));
        assert_eq!(d.events.len(),count);
    }

    #[test]
    fn focus_requires_unique_match() {
        let brave = |id| Target {
            id,
            app_id: Some("brave-browser".into()),
            title: None,
            workspace: None,
            focused: false,
            minimized: false,
            floating: false,
            column: None,
        };
        assert_eq!(
            named_focus("brave", &[brave(3)]).unwrap(),
            Action::Focus { id: 3 }
        );
        let windows = [brave(3), brave(48)];
        assert!(named_focus("brave", &windows).is_err());
        assert_eq!(
            named_focus("#48", &windows).unwrap(),
            Action::Focus { id: 48 }
        );
        assert!(named_focus("chrome", &windows).is_err());
    }
    #[test]
    fn pronouns_require_previous_target() {
        assert!(follow_up("minimize it", None).is_err());
        assert_eq!(
            follow_up("make it fullscreen", Some(12)).unwrap(),
            Some(Action::Fullscreen {
                id: 12,
                enabled: true
            })
        );
        assert_eq!(
            follow_up("restore it", Some(12)).unwrap(),
            Some(Action::Focus { id: 12 })
        );
        for s in ["don't minimize it", "close it", "minimize it?", "delete it"] {
            assert_eq!(follow_up(s, Some(12)).unwrap(), None);
        }
    }
}
