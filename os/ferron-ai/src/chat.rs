//! Session-only command chat. Replies describe observable desktop state.
#[path = "memory.rs"]
mod memory;
#[path = "navigation.rs"]
mod navigation;
#[path = "operations.rs"]
mod operations;
#[path = "plan.rs"]
pub(crate) mod plan;
#[path = "terminal.rs"]
mod terminal;
#[path = "window_names.rs"]
pub(crate) mod window_names;
use crate::harness::{self, Started, matches_app, move_to};
use crate::{
    desktop_commands::{self, CommandKind},
    live::{self, Command, Open},
    preview,
};
use ferron_ai::{Action, Desktop, Ferron, Mode, Result, Target};
#[cfg(test)]
use ferron_ipc::{Action as Ipc, WorkspaceReferenceArg};
use std::io::{self, BufRead, Write};
use std::time::{Duration, Instant};

const HELP: &str = "Try: Open an installed app by name · Open a new terminal · Switch to the other terminal · Switch to workspace 2 · How many apps are open? · Minimize it · Restore it · Make it fullscreen · Float this window. Try “tile all windows”, “float all windows”, “left left”, “right twice” or “scan Brave and explain”. Ask questions directly or say “Search the web for Rust tutorials”. Type forget to clear memory or exit to leave.";
const EXECUTE: Mode = Mode::Execute {
    confirmed_close: None,
};

/// What the island shows while the user still types or speaks.
#[derive(Debug, Default, PartialEq, serde::Serialize)]
struct Live {
    status: Option<String>,
    /// The whole text is a known command, so Enter is not needed.
    complete: bool,
}

/// Ferron always has one empty tab at the end and uses it for higher numbers.
fn tab_name(asked: u8, got: u8) -> String {
    if asked == got {
        format!("tab {got}")
    } else {
        format!("tab {got}, the last one")
    }
}

#[derive(Default)]
struct Chat {
    pending_close: Option<navigation::Pending>,
    pending_run: Option<terminal::Pending>,
    pending_folder: Option<terminal::FolderChoice>,
    /// A search that can be opened in the browser instead.
    pending_browse: Option<String>,
    /// What "3", "no, I mean" and other short follow-ups refer to.
    topic: memory::Topic,
    /// The last answer came from the web or the model, so a short text can go on with it.
    talking: bool,
    last_folder: Option<std::path::PathBuf>,
    /// Uses the name from Settings. Off in tests.
    polite: bool,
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

#[cfg(test)]
fn named_focus(name: &str, windows: &[Target]) -> Result<Action> {
    window_names::choose(name, windows, &[], None).map(|id| Action::Focus { id })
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

pub(crate) fn describe(action: &Action, ws: &[Target], apps: &[ferron_ai::App]) -> String {
    let label = |id: &u64| {
        ws.iter()
            .find(|w| w.id == *id)
            .map(|w| window_names::label(w, apps))
            .unwrap_or_else(|| "that window".into())
    };
    use Action::*;
    match action {
        Open { app } => format!(
            "open {}",
            apps.iter()
                .find(|a| a.id == *app)
                .map_or("that app", |a| a.name.as_str())
        ),
        Focus { id } => format!("focus {}", label(id)),
        Close { id } => format!("close {}", label(id)),
        Minimize { id } => format!("minimize {}", label(id)),
        Maximize { id, enabled } => format!(
            "{verb} {name}",
            name = label(id),
            verb = if *enabled { "maximize" } else { "unmaximize" }
        ),
        Fullscreen { id, enabled } => format!(
            "{verb} fullscreen for {name}",
            name = label(id),
            verb = if *enabled { "enable" } else { "disable" }
        ),
        Floating { id, enabled } => {
            format!(
                "{verb} {name}",
                name = label(id),
                verb = if *enabled { "float" } else { "tile" }
            )
        }
        Split { left, right } => format!("tile {} to the left of {}", label(left), label(right)),
        Volume { percent } => format!("set volume to {percent}%"),
        Brightness { percent } => format!("set brightness to {percent}%"),
    }
}
/// Words that can be meant for the desktop.
fn commandish(cmd: &str) -> bool {
    let mut words = cmd.split(|c: char| !c.is_alphanumeric() && c != '\'');
    words.any(|w| {
        matches!(
            w,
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
    })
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
    if commandish(cmd) {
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

/// Text that can't be meant for the desktop. Only this may reach a chat provider.
fn talk(text: &str) -> bool {
    !commandish(text)
        && !operations::defer(text)
        && !preview::looks_like_command(text)
        && mistyped(text).is_none()
}

/// "Clsoe" has the letters of "close", so it is a command and no conversation.
fn mistyped(text: &str) -> Option<String> {
    let sorted = |w: &str| {
        let mut letters: Vec<char> = w.chars().collect();
        letters.sort_unstable();
        letters
    };
    let (first, rest) = text.split_once(' ')?;
    [
        "open",
        "launch",
        "start",
        "close",
        "focus",
        "switch",
        "minimize",
        "maximize",
        "restore",
        "fullscreen",
        "move",
    ]
    .iter()
    .find(|verb| {
        **verb != first
            && verb.starts_with(&first[..first.chars().next().map_or(0, char::len_utf8)])
            && sorted(verb) == sorted(first)
    })
    .map(|verb| format!("{verb} {rest}"))
}

/// Answers greetings without a model, also "hiii" and "good morningg".
fn small_talk(text: &str, name: Option<&str>) -> Option<String> {
    let mut short = text
        .replace([',', '!', '.'], " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut last = None;
    short.retain(|c| last.replace(c) != Some(c));
    // Doubled letters are gone here, so "hello" is "helo".
    let short = [" ferron", " feron", " aether", " there", " buddy", " bro"]
        .iter()
        .find_map(|end| short.strip_suffix(end))
        .unwrap_or(&short);
    let hello = |greeting: &str| match name {
        Some(name) => format!("{greeting}, {name}! What can I help you with?"),
        None => format!("{greeting}! What can I help you with?"),
    };
    Some(match short {
        "hi" | "hey" | "helo" | "hlo" | "halo" | "hai" | "hy" | "yo" | "hola" | "sup"
        | "greetings" | "namaste" | "vanakam" => hello("Hi"),
        "god morning" | "morning" => hello("Good morning"),
        "god afternon" => hello("Good afternoon"),
        "god evening" => hello("Good evening"),
        "god night" => "Good night!".into(),
        "bye" | "god bye" | "godbye" | "bye bye" | "se you" | "se ya" => "Goodbye!".into(),
        "thanks" | "thank you" | "thanks a lot" | "thank you so much" | "thx" | "ty" => {
            "You're welcome!".into()
        }
        _ => return None,
    })
}

impl Chat {
    /// Runs the commands that are already clear in an unfinished text.
    fn live(&mut self, d: &mut impl Desktop, text: &str, idle: bool) -> Result<Live> {
        let mut live = Live::default();
        if self.pending_run.is_some() || self.pending_folder.is_some() {
            return Ok(live);
        }
        if self.choices.is_empty() && self.topic.repeat(text).is_some() {
            live.complete = idle;
            return Ok(live);
        }
        if operations::defer(text) {
            // Nothing runs early here, but a clear plan needs no Enter.
            return if idle && operations::parse(text).is_none() {
                self.planned(d, text)
            } else {
                Ok(live)
            };
        }
        let clauses = live::clauses(text);
        if clauses.is_empty()
            || self.pending_scan.is_some()
            || self.pending_close.is_some()
            || clauses
                .first()
                .is_some_and(|c| navigation::defer(&c.join(" ")))
        {
            self.started.clear();
            return Ok(live);
        }
        let apps = d.apps()?;
        let clauses = plan::expand(&apps, clauses);
        let mut waiting = false;
        for (i, clause) in clauses.iter().enumerate() {
            // Nothing can be added to this command anymore.
            let settled = idle || i + 1 < clauses.len();
            let phrase = clause.join(" ");
            let next = clauses.get(i + 1).map(|c| c.join(" "));
            if plan::later(&phrase)
                || self.started.len() <= i && next.is_some_and(|n| plan::is_project(&n))
            {
                // These run with the finished text.
                waiting = true;
                if idle && plan::compile(self, d, &apps, &clauses[..=i]).is_ok() {
                    continue;
                }
                return Ok(live);
            }
            let Some(command) = live::parse(&apps, clause) else {
                // Commands such as "minimize it" run with the finished text.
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
                        Started {
                            key,
                            fresh: false,
                            class: None,
                            before: Vec::new(),
                            at: Instant::now(),
                            tab: None,
                            reply,
                        }
                    }
                };
                self.started.push(started);
            }
            if let Command::Open(open) = &command {
                let started = &mut self.started[i];
                if let Some(tab) = open
                    .tab
                    .filter(|tab| started.tab.is_none_or(|(asked, _)| asked != *tab))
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
            self.recent = Some(started.clone());
            return Ok(if started.fresh {
                format!("Requested a new {name} window.")
            } else {
                format!("Opening {name}.")
            });
        };
        // Large apps need a while, and moving needs their window.
        let Some(id) = started.wait(d, Duration::from_secs(12))? else {
            return Ok(format!(
                "I requested {name}, but its window didn't appear in time to move it."
            ));
        };
        self.last = Some(id);
        let got = match started.tab {
            Some((asked, got)) if asked == tab => got,
            _ => move_to(d, id, tab)?,
        };
        Ok(format!("{name} is open in {}.", tab_name(tab, got)))
    }

    fn step(
        &mut self,
        d: &mut impl Desktop,
        i: usize,
        command: &Command,
        clause: &[String],
    ) -> Result<String> {
        match command {
            Command::Open(Open {
                id,
                name,
                tab,
                fresh,
                ..
            }) => {
                let started = match self.started.get(i) {
                    Some(s)
                        if s.key == *id
                            && (!*fresh
                                || s.fresh
                                || s.window(d, false)?
                                    .is_some_and(|w| !s.before.contains(&w.id))) =>
                    {
                        s.clone()
                    }
                    _ => Started::start(d, id, *fresh)?,
                };
                self.opened(d, id, name, *tab, &started)
            }
            Command::Tab(tab) => {
                let got = harness::focus_workspace(d, *tab)?;
                self.last = None;
                self.recent = None;
                let label = tab_name(*tab, got);
                let said = if clause.iter().any(|w| w == "tab") {
                    "tab"
                } else {
                    "workspace"
                };
                let label = label.replace("tab", said);
                self.topic = memory::Topic::number(format!("go to {said} {{}}"), got);
                Ok(format!("Switched to {label}."))
            }
            Command::Move { it, tab } => {
                if *it {
                    self.find_last(d)?;
                }
                let focused = d.windows()?.iter().find(|w| w.focused).map(|w| w.id);
                let id = if *it { self.last.or(focused) } else { focused }
                    .ok_or("No focused window.")?;
                let got = move_to(d, id, *tab)?;
                self.last = Some(id);
                self.topic = memory::Topic::number("move it to tab {}", got);
                Ok(format!("Moved the window to {}.", tab_name(*tab, got)))
            }
            Command::Window(_) => self.turn(d, &clause.join(" ")),
        }
    }

    /// Answers a finished text. Commands that already ran are not repeated.
    fn answer(&mut self, d: &mut impl Desktop, text: &str) -> Result<String> {
        let before = std::mem::take(&mut self.topic);
        self.talking = matches!(before, memory::Topic::Search(_) | memory::Topic::Talk);
        let waits = self.pending_scan.is_some()
            || self.pending_close.is_some()
            || self.pending_run.is_some()
            || self.pending_folder.is_some();
        if self.pending_folder.is_some() {
            return self.respond(d, text);
        }
        if let Some(reply) = self.browse(d, text, &before) {
            self.topic = before;
            return reply;
        }
        // Corrections such as "no, I mean the language".
        if !waits
            && self.choices.is_empty()
            && let memory::Topic::Search(last) = &before
        {
            match memory::correction(text, last) {
                Some(memory::Correction::Search(query)) => return self.search(&query, true),
                Some(memory::Correction::Unclear) => {
                    self.topic = before;
                    return Ok(format!(
                        "{} What should I search for instead?",
                        self.sorry()
                    ));
                }
                None => {}
            }
        }
        let again = before
            .repeat(text)
            .filter(|_| !waits && self.choices.is_empty());
        // Commands that ran while the text was coming have set their topic already.
        let early = !self.started.is_empty();
        let result = self.respond(d, again.as_deref().unwrap_or(text));
        if self.topic == memory::Topic::None && (early || result.is_err()) {
            self.topic = before;
        }
        result
    }

    /// What to call the user: the name from this chat, or the one from Settings.
    fn called(&self) -> String {
        match &self.name {
            Some(name) => name.clone(),
            None if self.polite => crate::persona::read().name(),
            None => String::new(),
        }
    }

    fn sorry(&self) -> String {
        match self.called() {
            name if name.is_empty() => "Sorry.".into(),
            name => format!("Sorry, {name}."),
        }
    }

    fn search(&mut self, query: &str, corrected: bool) -> Result<String> {
        self.topic = memory::Topic::Search(query.into());
        let results = crate::search::search(query).map(|found| match found {
            Some(results) => {
                self.conversation.note_search(query, &results);
                results
            }
            None => {
                self.pending_browse = Some(query.into());
                format!("I found no good results for “{query}”. Should I open it in your browser?")
            }
        });
        if !corrected {
            return results;
        }
        Ok(format!(
            "{} I'll search for “{query}”.\n{}",
            self.sorry(),
            results.unwrap_or_else(|e| e)
        ))
    }

    /// "Yes" after a search without good results, or "open it in the browser" after any search.
    fn browse(
        &mut self,
        d: &mut impl Desktop,
        text: &str,
        before: &memory::Topic,
    ) -> Option<Result<String>> {
        let offered = self.pending_browse.take();
        let lower = text.trim().to_lowercase();
        let plain = lower.trim_end_matches(['.', '!', '?']);
        let query = if matches!(
            plain,
            "yes" | "yes please" | "open it" | "ok" | "okay" | "sure"
        ) {
            offered?
        } else if offered.is_some() && matches!(plain, "no" | "no thanks" | "cancel") {
            return Some(Ok("Okay.".into()));
        } else {
            let memory::Topic::Search(last) = before else {
                return None;
            };
            let rest = plain
                .strip_prefix("please ")
                .unwrap_or(plain)
                .strip_prefix("open ")?;
            let what = [
                " in the browser",
                " in my browser",
                " in browser",
                " in a browser",
            ]
            .iter()
            .find_map(|end| rest.strip_suffix(end))?;
            matches!(
                what,
                "it" | "this" | "that" | "them" | "the results" | "the search"
            )
            .then(|| last.clone())?
        };
        let url =
            reqwest::Url::parse_with_params("https://duckduckgo.com/", [("q", query.as_str())]);
        Some(match url {
            Ok(url) => d
                .open_url(url.as_str())
                .map(|_| format!("Searching for “{query}” in your browser.")),
            Err(_) => Err("That search can't be opened.".into()),
        })
    }

    fn ask(&mut self, text: &str) -> Result<String> {
        self.topic = memory::Topic::Talk;
        self.conversation.ask(text)
    }

    /// The final wording of an answer.
    fn reply(&mut self, d: &mut impl Desktop, text: &str) -> String {
        let reply = self.answer(d, text).unwrap_or_else(|e| e);
        if self.polite {
            crate::persona::address(&reply, &self.called())
        } else {
            reply
        }
    }

    fn respond(&mut self, d: &mut impl Desktop, text: &str) -> Result<String> {
        if self.pending_scan.is_none()
            && self.pending_close.is_none()
            && let Some(reply) = self.terminal(d, text)
        {
            self.started.clear();
            self.choices.clear();
            return reply;
        }
        if self.pending_scan.is_none()
            && let Some(reply) = self.navigation(d, text)
        {
            self.started.clear();
            self.choices.clear();
            return reply;
        }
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
                let (id, fresh) = i
                    .checked_sub(1)
                    .and_then(|i| choices.get(i))
                    .ok_or("Choose a number from the list.")?;
                let app = d
                    .apps()?
                    .into_iter()
                    .find(|a| a.id == *id)
                    .ok_or("That app is no longer installed.")?;
                let started = Started::start(d, id, *fresh)?;
                return self.opened(d, id, &app.name, None, &started);
            }
        }
        if let Some(operation) = operations::parse(text) {
            self.pending_scan = None;
            let started = std::mem::take(&mut self.started);
            return self.operation(d, operation, started);
        }
        let clauses = live::clauses(text);
        let apps = if clauses.is_empty() || self.pending_scan.is_some() {
            Vec::new()
        } else {
            d.apps()?
        };
        let clauses = plan::expand(&apps, clauses);
        if clauses.len() > 1 || clauses.first().is_some_and(|c| plan::later(&c.join(" "))) {
            match plan::compile(self, d, &apps, &clauses) {
                Ok(steps) => {
                    self.pending_scan = None;
                    let reply = self.run_plan(d, &steps, &clauses);
                    self.started.clear();
                    return Ok(reply);
                }
                // Not a plan, such as "Make a list. Start with apples".
                Err((0, _)) if self.started.is_empty() && !plan::later(&clauses[0].join(" ")) => {}
                Err((i, error)) => {
                    let ran = self.started.len();
                    self.started.clear();
                    if clauses.len() == 1 {
                        return Ok(error);
                    }
                    let note = match ran {
                        0 => "I didn't start any step.".to_owned(),
                        1 => "I ran only the first step.".to_owned(),
                        n => format!("I ran only the first {n} steps."),
                    };
                    return Ok(format!(
                        "Step {} of {}, “{}”: {error} {note}",
                        i + 1,
                        clauses.len(),
                        clauses[i].join(" ")
                    ));
                }
            }
        }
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
                Some(Command::Open(open))
                    if open.complete || self.started.get(i).is_some_and(|s| s.key == open.id) =>
                {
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
            let page = crate::browser::read(url)?;
            let answer = crate::browser::explain(
                "Explain the content of this page.",
                &format!("[1] {page}"),
            )?;
            return Ok(format!("{answer}\n[1] {url}"));
        }
        if let Some(query) = crate::search::query(text) {
            return self.search(query, false);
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
        if let Some(reply) = small_talk(cmd.trim_end_matches('?'), self.name.as_deref()) {
            return Ok(reply);
        }
        match plain {
            "what is my name"|"whats my name"|"what's my name"|"who am i"|"do you remember my name"|"do you know my name" =>
                return Ok(self.name.as_ref().map_or_else(||"You haven’t told me your name in this chat yet.".into(),|name|format!("Your name is {name}."))),
            "forget my name" => { self.name=None;return Ok("I’ve forgotten your name.".into()); }
            "help" => return Ok(HELP.into()),
            "help me" | "can you help me" | "could you help me" | "can you help" | "please help me" | "i need help" => return Ok("Of course. What would you like to do? I can explain a topic, scan an app, or arrange your windows.".into()),
            "how are you" => return Ok("I'm ready to help. What would you like to do?".into()),
            // In a conversation these answer the last question.
            "ok" | "okk" | "okay" | "no" | "nope" if !self.talking => return Ok("Okay.".into()),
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
                self.topic = memory::Topic::None;
                self.last_folder = None;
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
        if let Some(("pen" | "oen", name)) = cmd.split_once(' ') {
            return Ok(format!("Did you mean “open {name}”?"));
        }
        if let Some(command) = mistyped(cmd) {
            return Ok(format!("Did you mean “{command}”?"));
        }
        let polite = ["can you ", "could you ", "would you "]
            .iter()
            .find_map(|prefix| cmd.strip_prefix(prefix));
        let phrase = polite.map(|s| s.trim_end_matches('?')).unwrap_or(cmd);
        let phrase = phrase.strip_prefix("please ").unwrap_or(phrase);
        let phrase = phrase.strip_suffix(" please").unwrap_or(phrase);
        let question = phrase.trim_end_matches('?');
        if !legacy && window_names::inventory(question) {
            return Ok(window_names::summary(
                &d.windows()?,
                &d.apps()?,
                !question.contains("how many") && !question.starts_with("count "),
            ));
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
                    let apps = d.apps()?;
                    let id = window_names::choose(name, &ws, &apps, self.last)?;
                    let label = window_names::label(
                        ws.iter().find(|w| w.id == id).ok_or("Window closed.")?,
                        &apps,
                    );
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
            return self.ask(text);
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
        // Everything that can't be meant for the desktop is conversation, such as "tell a joke"
        // or "and in python?". "Make it shorter" only continues an answer.
        let shorter = self.talking
            && phrase.starts_with("make it ")
            && !commandish(greeting)
            && !operations::defer(text);
        let window = window_names::focus_query(phrase).is_some()
            || !self.talking && !matches!(follow_up(phrase, self.last), Ok(None));
        if talk(phrase) && talk(greeting) && !window || shorter {
            return self.ask(text);
        }
        let action = if let Some(a) = follow_up(phrase, self.last)? {
            a
        } else if let Some(name) = window_names::focus_query(phrase) {
            let windows = d.windows()?;
            let apps = d.apps()?;
            Action::Focus {
                id: window_names::choose(name, &windows, &apps, self.last)?,
            }
        } else if let Some(("open" | "launch" | "start" | "run", name)) = phrase.split_once(' ') {
            let name = name
                .strip_prefix("a ")
                .or_else(|| name.strip_prefix("the "))
                .unwrap_or(name);
            let fresh = ["new ", "another ", "fresh "]
                .iter()
                .find_map(|p| name.strip_prefix(p));
            let key = live::squash(fresh.unwrap_or(name));
            let all = d.apps()?;
            let mut matches: Vec<_> = all
                .iter()
                .filter(|a| {
                    live::squash(&a.name) == key
                        || key == "terminal" && a.categories.iter().any(|c| c == "TerminalEmulator")
                })
                .collect();
            if matches.is_empty() {
                matches = live::kind(&all, std::slice::from_ref(&key));
            }
            // Words that an app lists for its search are only good enough for a suggestion.
            if matches.is_empty() {
                matches = all
                    .iter()
                    .filter(|a| key.len() > 2 && a.keywords.iter().any(|k| live::squash(k) == key))
                    .collect();
            }
            if !matches.is_empty() {
                let mut reply = String::from(if matches.len() == 1 {
                    "Did you mean this app? Reply with 1 to open it."
                } else {
                    "Which app should I open? Reply with its number."
                });
                for (i, app) in matches.into_iter().take(9).enumerate() {
                    reply.push_str(&format!(
                        "\n{}. {} ({})",
                        i + 1,
                        app.name,
                        app.id.trim_end_matches(".desktop")
                    ));
                    self.choices.push((app.id.clone(), fresh.is_some()));
                }
                return Ok(reply);
            }
            return Ok(format!(
                "I couldn't match “{name}” to an installed app. Try its launcher name."
            ));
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
            let proposal = preview::description(d, text)
                .map_err(|_| "I couldn't match that to a command. Type help for examples.")?;
            return Ok(format!(
                "Preview only. I would {}. Nothing was changed.",
                proposal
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
        let outcome = harness::execute(d, action, EXECUTE)?;
        let apps = d.apps().unwrap_or_default();
        let action = outcome.action;
        let ws = outcome.windows;
        if outcome.verified == Some(false) {
            return Ok(format!(
                "I couldn't verify the request to {}.",
                describe(&action, &ws, &apps)
            ));
        }
        self.last = Some(id);
        if outcome.verified.is_none() {
            return Ok(format!(
                "Requested to {}.",
                describe(&action, &d.windows()?, &apps)
            ));
        }
        let w = ws
            .iter()
            .find(|w| w.id == id)
            .ok_or("That window is no longer open.")?;
        let name = window_names::label(w, &apps);
        Ok(match action {
            Action::Focus { .. } => format!("Focused {name}."),
            Action::Minimize { .. } => format!("Minimized {name}."),
            Action::Floating { enabled, .. } => {
                format!("{name} is {}.", if enabled { "floating" } else { "tiled" })
            }
            _ => unreachable!(),
        })
    }
}

pub fn run() -> io::Result<()> {
    let mut chat = Chat {
        polite: true,
        ..Default::default()
    };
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
        let reply = chat.reply(&mut desktop, text);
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
    let chat = Chat {
        polite: true,
        ..Default::default()
    };
    serve_lines(
        chat,
        &mut Ferron::default(),
        io::stdin().lock(),
        io::stdout(),
    )
}

fn serve_lines(
    mut chat: Chat,
    d: &mut impl Desktop,
    input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    for line in input.lines() {
        let request: serde_json::Value = serde_json::from_str(&line?).unwrap_or_default();
        if let Some(text) = request["live"].as_str() {
            let live = chat
                .live(d, text, request["idle"] == true)
                .unwrap_or_else(|error| Live {
                    status: Some(error),
                    complete: false,
                });
            writeln!(output, "{}", serde_json::to_string(&live)?)?;
            output.flush()?;
            continue;
        }
        let reply = match request.as_str() {
            Some(text) => chat.reply(d, text.trim()),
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
            ("hii", "Hi!"),
            ("Hiii!!", "Hi!"),
            ("heyyy", "Hi!"),
            ("helloo ferron", "Hi!"),
            ("yo", "Hi!"),
            ("hi there", "Hi!"),
            ("good morningg", "Good morning!"),
            ("thankss", "You're welcome"),
            ("byee", "Goodbye"),
            ("okk", "Okay"),
            ("clsoe firefox", "Did you mean “close firefox”"),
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
    fn everything_but_commands_is_conversation() {
        for text in [
            "nice",
            "tell a joke",
            "i am bored",
            "blood language",
            "lunch ideas",
            "you are funny",
            "no not that",
        ] {
            assert!(talk(text), "{text}");
        }
        for text in [
            "close",
            "firefox window",
            "clsoe firefox",
            "shutdown",
            "show desktop",
            "make it bigger",
            "terminal",
            "my password",
        ] {
            assert!(!talk(text), "{text}");
        }
    }
    #[test]
    fn serve_answers_each_line_and_remembers() {
        let input = b"\"call me sam\"\nnot json\n\"who am i?\"\n\"help\"\n";
        let mut output = Vec::new();
        serve_lines(
            Chat::default(),
            &mut Ferron::default(),
            &input[..],
            &mut output,
        )
        .unwrap();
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
        active: u8,
        ignore_move: bool,
    }
    #[test]
    fn monitor_commands_use_real_output_names() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.answer(&mut d, "open second screen").unwrap();
        assert!(d.events[0].contains("DP-1"));
        chat.live(&mut d, "open vscode", false).unwrap();
        chat.answer(&mut d, "open VS Code on monitor 2").unwrap();
        assert_eq!(
            d.events.iter().filter(|s| s.starts_with("open ")).count(),
            1
        );
        assert!(d.events.last().unwrap().contains("DP-1"));
        chat.answer(&mut d, "move this window to monitor 1")
            .unwrap();
        assert!(d.events.last().unwrap().contains("eDP-1"));
        assert!(chat.answer(&mut d, "open Firefox on monitor 3").is_err());
        assert_eq!(d.windows.len(), 1);
        for input in [
            "reboot",
            "shut down",
            "go to terminal go to folder aether in terminal and type codex",
        ] {
            assert_eq!(chat.live(&mut d, input, true).unwrap(), Live::default());
        }
    }

    impl Desktop for Fake {
        fn settings_page(&mut self, flag: &str) -> Result<()> {
            self.events.push(flag.into());
            Ok(())
        }
        fn settings_pages(&mut self) -> Result<Vec<ferron_ai::SettingsPage>> {
            Ok([
                ("Top Bar", "--topbar", "clock"),
                ("Sound", "--sound", "headphones"),
                ("Bluetooth", "--bluetooth", "headphones"),
                ("Desktop & Dock", "--desktop-dock", "hotcorners"),
                ("Night Light", "--night-light", "blue light"),
            ]
            .map(|(name, flag, word)| ferron_ai::SettingsPage {
                name: name.into(),
                flag: flag.into(),
                names: vec![flag[2..].into()],
                keywords: vec![word.into()],
            })
            .into())
        }
        fn open_url(&mut self, url: &str) -> Result<()> {
            self.events.push(url.into());
            Ok(())
        }
        fn folders(
            &mut self,
            name: &str,
            inside: Option<&std::path::Path>,
        ) -> Vec<std::path::PathBuf> {
            if let Some(inside) = inside {
                return if name == "docs" {
                    vec![inside.join(name)]
                } else {
                    Vec::new()
                };
            }
            if name == "notes" {
                return vec!["/work/notes".into(), "/archive/old/notes".into()];
            }
            if name == "ridemap-rust" {
                return vec!["/home/me/Desktop/ridemap/ridemap-rust".into()];
            }
            if name.eq_ignore_ascii_case("jsip") {
                vec!["/work/jsip".into()]
            } else {
                Vec::new()
            }
        }
        fn open_terminal(
            &mut self,
            app: &str,
            folder: &std::path::Path,
            command: Option<&str>,
        ) -> Result<()> {
            self.launch(app)?;
            *self.events.last_mut().unwrap() =
                format!("terminal {} {}", folder.display(), command.unwrap_or("-"));
            Ok(())
        }
        fn projects(&mut self) -> Vec<ferron_ai::Project> {
            [("aether", true), ("site", false)]
                .map(|(name, recent)| ferron_ai::Project {
                    name: name.into(),
                    path: format!("/home/me/{name}").into(),
                    recent,
                })
                .into()
        }
        fn open_folder(&mut self, app: &str, folder: &std::path::Path, reuse: bool) -> Result<()> {
            let name = folder.file_name().unwrap().to_string_lossy();
            if reuse {
                self.events.push(format!("folder {name} here"));
            } else {
                self.launch(app)?;
                *self.events.last_mut().unwrap() = format!("folder {name}");
            }
            self.windows.last_mut().unwrap().title =
                Some(format!("main.rs - {name} - Visual Studio Code"));
            Ok(())
        }
        fn outputs(&mut self) -> Result<Vec<String>> {
            Ok(vec!["eDP-1".into(), "DP-1".into()])
        }
        fn windows(&mut self) -> Result<Vec<Target>> {
            Ok(self.windows.clone())
        }
        fn apps(&mut self) -> Result<Vec<ferron_ai::App>> {
            Ok([
                ("vscode", "Visual Studio Code"),
                ("org.mozilla.firefox", "Firefox"),
                ("io.example.Orbit", "Orbit Sketch"),
                ("Alacritty", "Terminal"),
            ]
            .map(|(id, name)| ferron_ai::App {
                id: format!("{id}.desktop"),
                name: name.into(),
                categories: match id {
                    "vscode" => vec!["IDE".into()],
                    "io.example.Orbit" => vec!["Spreadsheet".into()],
                    _ => Vec::new(),
                },
                keywords: if id == "io.example.Orbit" {
                    vec!["planets".into()]
                } else {
                    Vec::new()
                },
                ..Default::default()
            })
            .into())
        }
        fn workspaces(&mut self) -> Result<Vec<ferron_ipc::Workspace>> {
            let mut all: Vec<_> = (1..=2)
                .map(|idx| ferron_ipc::Workspace {
                    id: if idx == 1 { 1 } else { 42 },
                    idx,
                    name: None,
                    output: Some("DP-1".into()),
                    is_active: idx == self.active.max(1),
                    is_focused: idx == self.active.max(1),
                    is_urgent: false,
                    active_window_id: None,
                })
                .collect();
            all.push(ferron_ipc::Workspace {
                id: 99,
                output: Some("eDP-1".into()),
                is_active: true,
                is_focused: false,
                ..all[0].clone()
            });
            Ok(all)
        }
        fn send(&mut self, action: Ipc) -> Result<()> {
            if !self.ignore_move {
                match &action {
                    Ipc::MoveWindowToMonitor {
                        id: Some(id),
                        output,
                    } => {
                        self.windows
                            .iter_mut()
                            .find(|w| w.id == *id)
                            .unwrap()
                            .workspace = Some(if output == "DP-1" { 1 } else { 99 });
                    }
                    Ipc::FocusWorkspace {
                        reference: WorkspaceReferenceArg::Id(id),
                    } => self.active = if *id == 42 { 2 } else { 1 },
                    Ipc::MoveWindowToWorkspace {
                        window_id: Some(id),
                        reference: WorkspaceReferenceArg::Id(dest),
                        ..
                    } => {
                        self.windows
                            .iter_mut()
                            .find(|w| w.id == *id)
                            .unwrap()
                            .workspace = Some(*dest);
                    }
                    _ => {}
                }
            }
            self.events.push(match action {
                Ipc::MoveWindowToWorkspace {
                    window_id,
                    reference,
                    ..
                } => format!("move {window_id:?} {reference:?}"),
                Ipc::CloseWindow { id: Some(id) } => {
                    self.windows.retain(|w| w.id != id);
                    format!("close {id}")
                }
                Ipc::FocusWindow { id } => {
                    for w in &mut self.windows {
                        w.focused = w.id == id;
                    }
                    format!("focus {id}")
                }
                Ipc::MinimizeWindow { id } => {
                    self.windows
                        .iter_mut()
                        .find(|w| w.id == id)
                        .unwrap()
                        .minimized = true;
                    format!("minimize {id}")
                }
                Ipc::MoveColumnToIndex { index } => {
                    let from = self
                        .windows
                        .iter()
                        .find(|w| w.focused)
                        .and_then(|w| w.column)
                        .unwrap();
                    for w in &mut self.windows {
                        w.column = w.column.map(|c| {
                            if c == from {
                                index
                            } else {
                                c - usize::from(c > from)
                                    + usize::from(c - usize::from(c > from) >= index)
                            }
                        });
                    }
                    format!("column {index}")
                }
                other => format!("{other:?}"),
            });
            Ok(())
        }
        fn launch_new(&mut self, id: &str) -> Result<()> {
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
                app_id: Some(
                    match id {
                        "vscode.desktop" => "code",
                        "org.mozilla.firefox.desktop" => "firefox",
                        other => other.trim_end_matches(".desktop"),
                    }
                    .into(),
                ),
                title: None,
                workspace: Some(1),
                focused: true,
                minimized: false,
                floating: false,
                column: Some(self.windows.len() + 1),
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
        assert_eq!(
            (live.status.as_deref(), live.complete),
            (Some("Opening Visual Studio Code…"), false)
        );
        assert_eq!(d.events, ["open vscode.desktop"]);
        for text in [
            "open the vscode ",
            "open the vscode in",
            "Open the VS Code in tab",
        ] {
            assert!(!chat.live(&mut d, text, true).unwrap().complete || text.ends_with(' '));
        }
        chat.live(&mut d, "open the vscode in tab 2", false)
            .unwrap();
        assert!(
            chat.live(&mut d, "open the vscode in tab 2", true)
                .unwrap()
                .complete
        );
        let reply = chat.answer(&mut d, "Open the VS Code in tab 2.").unwrap();
        assert_eq!(reply, "Visual Studio Code is open in tab 2.");
        assert_eq!(d.events, ["open vscode.desktop", "move Some(1) Id(42)"]);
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
        assert_eq!(
            chat.answer(&mut d, "In tab 2.").unwrap(),
            "Moved the window to tab 2."
        );
        assert_eq!(d.events, ["open vscode.desktop", "move Some(1) Id(42)"]);
    }

    #[test]
    fn several_commands_run_once_and_in_order() {
        let text = "open firefox and then open vscode and minimize it";
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for (end, _) in text.char_indices() {
            chat.live(&mut d, &text[..end], false).unwrap();
        }
        assert_eq!(
            d.events,
            ["open org.mozilla.firefox.desktop", "open vscode.desktop"]
        );
        assert!(chat.live(&mut d, text, true).unwrap().complete);
        let reply = chat.answer(&mut d, text).unwrap();
        assert_eq!(
            reply,
            "Opening Firefox. Opening Visual Studio Code. Minimized Visual Studio Code."
        );
        assert_eq!(d.events[2..], ["minimize 2"]);
    }

    #[test]
    fn apps_named_in_a_row_open_at_once() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        let start = Instant::now();
        chat.live(&mut d, "open vscode", false).unwrap();
        chat.live(&mut d, "open vscode open firefox", false)
            .unwrap();
        assert_eq!(
            d.events,
            ["open vscode.desktop", "open org.mozilla.firefox.desktop"]
        );
        // Windows that never appear must not hold up the answer.
        d.windows.clear();
        let reply = chat.answer(&mut d, "Open VS Code. Open Firefox.").unwrap();
        assert_eq!(reply, "Opening Visual Studio Code. Opening Firefox.");
        assert!(d.events.len() == 2 && start.elapsed() < Duration::from_millis(500));
    }

    #[test]
    fn questions_and_cancelled_commands_do_nothing_early() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for text in [
            "what is rust",
            "how do i open vscode",
            "don't open vscode",
            "close this window",
            "/ask open vscode",
        ] {
            assert_eq!(
                chat.live(&mut d, text, true).unwrap(),
                Live::default(),
                "{text}"
            );
        }
        assert!(d.events.is_empty());
    }

    #[test]
    fn live_lines_get_objects() {
        let input = b"{\"live\":\"open vscode\"}\n\"open vscode\"\n";
        let (mut output, mut d) = (Vec::new(), Fake::default());
        serve_lines(Chat::default(), &mut d, &input[..], &mut output).unwrap();
        let output = String::from_utf8(output).unwrap();
        let lines: Vec<_> = output.lines().collect();
        assert_eq!(
            lines[0],
            r#"{"status":"Opening Visual Studio Code…","complete":false}"#
        );
        assert_eq!(lines[1], r#""Opening Visual Studio Code.""#);
        assert_eq!(d.events.len(), 1);
    }

    #[test]
    fn settings_pages_use_native_flags_once() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for text in [
            "open topbar in settings",
            "can you open top bar settings?",
            "open settings top bar",
            "open sound in settings",
        ] {
            assert_eq!(chat.live(&mut d, text, true).unwrap(), Live::default());
            assert!(
                chat.answer(&mut d, text)
                    .unwrap()
                    .contains("Ferron Settings")
            );
        }
        assert_eq!(d.events, ["--topbar", "--topbar", "--topbar", "--sound"]);
    }

    #[test]
    fn a_number_goes_on_with_the_last_command() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        // The same way as in the island: first while typing, then the finished text.
        assert!(
            chat.live(&mut d, "go to workspace 2", true)
                .unwrap()
                .complete
        );
        assert_eq!(
            chat.answer(&mut d, "go to workspace 2").unwrap(),
            "Switched to workspace 2."
        );
        assert!(chat.live(&mut d, "1", true).unwrap().complete);
        assert_eq!(
            chat.answer(&mut d, "1").unwrap(),
            "Switched to workspace 1."
        );
        assert_eq!(
            chat.answer(&mut d, "next").unwrap(),
            "Switched to workspace 2."
        );
        chat.answer(&mut d, "open firefox").unwrap();
        assert!(
            !chat
                .answer(&mut d, "1")
                .is_ok_and(|r| r.contains("workspace"))
        );
    }

    #[test]
    fn a_search_can_continue_in_the_browser() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.topic = memory::Topic::Search("rust & c".into());
        chat.answer(&mut d, "open it in the browser").unwrap();
        chat.pending_browse = Some("aether".into());
        chat.answer(&mut d, "yes").unwrap();
        chat.pending_browse = Some("aether".into());
        assert_eq!(chat.answer(&mut d, "no").unwrap(), "Okay.");
        let _ = chat.answer(&mut d, "yes");
        assert_eq!(
            d.events,
            [
                "https://duckduckgo.com/?q=rust+%26+c",
                "https://duckduckgo.com/?q=aether"
            ]
        );
    }

    #[test]
    fn opens_a_terminal_in_a_folder_and_runs_a_command() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        assert!(
            chat.answer(&mut d, "open terminal in path jsip and run this command")
                .unwrap()
                .starts_with("Which command")
        );
        assert_eq!(
            chat.live(&mut d, "npm start", true).unwrap(),
            Live::default()
        );
        chat.answer(&mut d, "npm start").unwrap();
        chat.answer(
            &mut d,
            "Open terminal in JSIP and run cargo run --bin MyApp.",
        )
        .unwrap();
        assert_eq!(
            d.events,
            [
                "terminal /work/jsip npm start",
                "terminal /work/jsip cargo run --bin MyApp"
            ]
        );
        d.events.clear();
        assert!(
            chat.answer(&mut d, "open terminal in there and run rm -rf build")
                .unwrap()
                .ends_with("Say yes or cancel.")
        );
        chat.answer(&mut d, "cancel").unwrap();
        assert!(d.events.is_empty());
        chat.answer(&mut d, "open terminal in jsip and run rm -rf build")
            .unwrap();
        chat.answer(&mut d, "open firefox").unwrap();
        // The question is gone after another command.
        let _ = chat.answer(&mut d, "yes");
        assert_eq!(d.events, ["open org.mozilla.firefox.desktop"]);
        d.events.clear();
        let reply = chat
            .answer(&mut d, "open terminal in jsip and split with firefox")
            .unwrap();
        assert_eq!(steps(&d), ["terminal /work/jsip -"], "{reply}");
        assert!(reply.contains("side by side"), "{reply}");
        d.events.clear();
        chat.answer(&mut d, "open terminal in docs inside the jsip")
            .unwrap();
        chat.answer(
            &mut d,
            "open terminal in the docs folder of jsip and run ls",
        )
        .unwrap();
        assert_eq!(
            d.events,
            ["terminal /work/jsip/docs -", "terminal /work/jsip/docs ls"]
        );
        assert!(
            chat.answer(&mut d, "open terminal in src in jsip")
                .unwrap_err()
                .contains("“src” in /work/jsip")
        );
        assert!(
            chat.answer(&mut d, "open terminal in music")
                .unwrap_err()
                .contains("couldn't find")
        );
    }

    /// The steps that matter, without the layout details of a split.
    fn steps(d: &Fake) -> Vec<&str> {
        d.events
            .iter()
            .map(String::as_str)
            .filter(|e| {
                [
                    "open", "new", "folder", "terminal", "--", "minimize", "close",
                ]
                .iter()
                .any(|p| e.starts_with(p))
            })
            .collect()
    }

    #[test]
    fn plans_an_editor_a_project_and_a_split() {
        let text = "Open VS Code, load my project and split with terminal.";
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.answer(&mut d, text).unwrap();
        assert_eq!(
            steps(&d),
            ["folder aether", "new", "open Alacritty.desktop"]
        );
        let text = "Open VS Code, open my project and split with terminal.";
        // Everything at once.
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        assert!(chat.live(&mut d, text, true).unwrap().complete);
        assert!(d.events.is_empty());
        let reply = chat.answer(&mut d, text).unwrap();
        assert_eq!(
            steps(&d),
            ["folder aether", "new", "open Alacritty.desktop"],
            "{reply}"
        );
        assert!(
            reply.contains("Opened aether in Visual Studio Code.")
                && reply.contains("Terminal are side by side"),
            "{reply}"
        );
        assert_eq!(
            d.windows.iter().map(|w| w.column).collect::<Vec<_>>(),
            [Some(1), Some(2)]
        );
        // Heard word by word. The editor starts early and then shows the project.
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for part in [
            "Open VS Code,",
            "Open VS Code, open my",
            "Open VS Code, open my project",
        ] {
            chat.live(&mut d, part, false).unwrap();
        }
        assert_eq!(d.events, ["open vscode.desktop"]);
        chat.answer(&mut d, text).unwrap();
        assert_eq!(
            steps(&d),
            [
                "open vscode.desktop",
                "folder aether here",
                "new",
                "open Alacritty.desktop"
            ]
        );
        assert_eq!(d.windows.len(), 2);
    }

    #[test]
    fn split_uses_open_windows_and_earlier_steps() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        d.launch("Alacritty.desktop").unwrap();
        d.launch("org.mozilla.firefox.desktop").unwrap();
        d.events.clear();
        let reply = chat.answer(&mut d, "split firefox and terminal").unwrap();
        assert!(steps(&d).is_empty(), "{reply}");
        assert_eq!(
            d.windows.iter().map(|w| w.column).collect::<Vec<_>>(),
            [Some(2), Some(1)],
            "{reply}"
        );
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        let reply = chat
            .answer(&mut d, "open firefox and vs code and split them")
            .unwrap();
        assert_eq!(
            steps(&d),
            ["open org.mozilla.firefox.desktop", "open vscode.desktop"],
            "{reply}"
        );
        assert!(
            reply.contains("Firefox and Visual Studio Code are side by side"),
            "{reply}"
        );
    }

    #[test]
    fn a_plan_is_checked_before_it_starts() {
        for (text, why) in [
            (
                "open firefox and then open the music project",
                "couldn't find a project",
            ),
            ("open firefox, make coffee", "don't know how"),
            ("open firefox, open nothing", "couldn't match"),
            ("close firefox and open terminal", "last step"),
        ] {
            let (mut chat, mut d) = (Chat::default(), Fake::default());
            let reply = chat.answer(&mut d, text).unwrap();
            assert!(
                reply.contains(why) && reply.contains("didn't start any step"),
                "{text}: {reply}"
            );
            assert!(d.events.is_empty(), "{text}");
        }
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        let reply = chat
            .answer(
                &mut d,
                "open sound settings, open firefox, minimize it and close firefox",
            )
            .unwrap();
        assert_eq!(
            steps(&d),
            ["--sound", "open org.mozilla.firefox.desktop", "minimize 1"],
            "{reply}"
        );
        assert!(reply.ends_with("Say yes or cancel."), "{reply}");
        chat.answer(&mut d, "yes").unwrap();
        assert!(d.windows.is_empty());
    }

    #[test]
    fn finds_new_pages_and_kinds_of_apps() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        for text in [
            "open night light settings",
            "open blue light in settings",
            "open desktop and dock settings",
        ] {
            assert!(
                chat.answer(&mut d, text)
                    .unwrap()
                    .contains("Ferron Settings"),
                "{text}"
            );
        }
        assert_eq!(
            d.events,
            ["--night-light", "--night-light", "--desktop-dock"]
        );
        assert!(
            chat.answer(&mut d, "open headphones settings")
                .unwrap_err()
                .contains("Sound and Bluetooth")
        );
        d.events.clear();
        chat.live(&mut d, "open spreadsheet", false).unwrap();
        assert!(d.events.is_empty());
        chat.answer(&mut d, "open a spreadsheet").unwrap();
        assert_eq!(d.events, ["open io.example.Orbit.desktop"]);
        assert!(
            chat.answer(&mut d, "open planets")
                .unwrap()
                .contains("Orbit Sketch")
        );
        assert_eq!(d.events.len(), 1);
        chat.answer(&mut d, "1").unwrap();
        assert_eq!(d.events.len(), 2);
    }

    #[test]
    fn close_is_bound_to_the_confirmed_window() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        d.launch("EpicGamesLauncher.exe.desktop").unwrap();
        d.windows[0].title = Some("Epic Games Launcher".into());
        let request = "close Epic Games Launcher";
        assert_eq!(chat.live(&mut d, request, true).unwrap(), Live::default());
        assert!(chat.answer(&mut d, request).unwrap().contains("Say yes"));
        chat.answer(&mut d, "cancel").unwrap();
        assert_eq!(d.windows.len(), 1);
        chat.answer(&mut d, "close epic").unwrap();
        d.windows[0].title = None;
        assert!(chat.answer(&mut d, "yes").is_err());
        chat.answer(&mut d, request).unwrap();
        d.launch("Alacritty.desktop").unwrap();
        assert!(chat.answer(&mut d, "yes").unwrap().starts_with("Closed"));
        assert_eq!(d.windows.len(), 1);
        assert_eq!(d.windows[0].id, 2);
    }

    #[test]
    fn terminal_folder_choices() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.answer(&mut d, "open ridemap-rust path in the terminal")
            .unwrap();
        assert_eq!(
            d.events,
            ["terminal /home/me/Desktop/ridemap/ridemap-rust -"]
        );
        d.events.clear();
        let ask = "open notes in the terminal";
        let reply = chat.answer(&mut d, ask).unwrap();
        assert!(reply.contains("1. /work/notes") && reply.contains("2. /archive/old/notes"));
        chat.answer(&mut d, "4").unwrap();
        assert!(d.events.is_empty());
        chat.answer(&mut d, "the second one").unwrap();
        assert_eq!(d.events, ["terminal /archive/old/notes -"]);
        chat.answer(&mut d, ask).unwrap();
        chat.answer(&mut d, "cancel").unwrap();
        assert_eq!(d.events.len(), 1);
        chat.answer(&mut d, "open terminal in notes and run rm -rf build")
            .unwrap();
        chat.answer(&mut d, "1").unwrap();
        assert_eq!(d.events.len(), 1);
        chat.answer(&mut d, "cancel").unwrap();
    }

    #[test]
    fn harness_preserves_preview_and_close_permissions() {
        let mut d = Fake::default();
        d.launch("Alacritty.desktop").unwrap();
        let preview = harness::execute(&mut d, Action::Minimize { id: 1 }, Mode::Preview).unwrap();
        assert_eq!(preview.verified, None);
        assert!(harness::execute(&mut d, Action::Close { id: 1 }, EXECUTE).is_err());
        assert!(move_to(&mut d, 1, 0).is_err());
        assert_eq!(d.events.len(), 1);
        let result = harness::execute(&mut d, Action::Minimize { id: 1 }, EXECUTE).unwrap();
        assert_eq!(result.verified, Some(true));
    }

    #[test]
    fn workspace_index_is_local_to_the_windows_output() {
        let mut d = Fake::default();
        d.launch("Alacritty.desktop").unwrap();
        d.windows[0].workspace = Some(99);
        assert_eq!(move_to(&mut d, 1, 2).unwrap(), 1);
        assert_eq!(d.windows[0].workspace, Some(99));
        let snapshot = harness::context(&mut d).unwrap();
        assert_eq!(snapshot["windows"][0]["workspace"], 99);
        assert_eq!(snapshot["monitors"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn another_terminal_moves_only_the_new_window() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        d.launch("Alacritty.desktop").unwrap();
        let answer = chat
            .answer(&mut d, "open another terminal on workspace 2")
            .unwrap();
        assert_eq!(answer, "Terminal is open in tab 2.");
        assert_eq!(d.windows.len(), 2);
        assert_eq!(d.windows[0].workspace, Some(1));
        assert_eq!(d.windows[1].workspace, Some(42));
        assert_eq!(d.events[1], "new");
        d.ignore_move = true;
        assert!(move_to(&mut d, 1, 2).is_err());
        assert_eq!(d.events.iter().filter(|e| e.starts_with("move")).count(), 2);
    }

    #[test]
    fn catalog_windows_and_workspace_language() {
        let (mut chat, mut d) = (Chat::default(), Fake::default());
        chat.answer(&mut d, "open Orbit Sketch").unwrap();
        chat.answer(&mut d, "open terminal").unwrap();
        chat.answer(&mut d, "open new terminal").unwrap();
        assert_eq!(
            d.events,
            [
                "open io.example.Orbit.desktop",
                "open Alacritty.desktop",
                "new",
                "open Alacritty.desktop"
            ]
        );
        d.windows[1].title = Some("Codex".into());
        d.windows[2].title = Some("btop".into());
        assert_eq!(
            chat.answer(&mut d, "how many apps are opened?").unwrap(),
            "2 apps are open across 3 windows."
        );
        assert!(
            chat.answer(&mut d, "the other one")
                .unwrap()
                .contains("Codex")
        );
        assert!(
            chat.answer(&mut d, "switch to the other terminal")
                .unwrap()
                .contains("btop")
        );
        assert!(
            chat.answer(&mut d, "focus Codex")
                .unwrap()
                .contains("Codex")
        );
        assert!(
            chat.answer(&mut d, "focus the second terminal")
                .unwrap()
                .contains("btop")
        );
        let list = chat.answer(&mut d, "what apps are open?").unwrap();
        assert!(list.contains("Terminal — Codex") && !list.contains('#'));
        for phrase in [
            "switching to 2 workspace",
            "switch to the second workspace",
            "workspace 2",
            "go to 2nd desktop",
            "take me to workspace two",
        ] {
            assert_eq!(
                chat.answer(&mut d, phrase).unwrap(),
                "Switched to workspace 2.",
                "{phrase}"
            );
        }
    }

    #[test]
    fn preview_uses_the_title_and_does_not_expose_the_id() {
        let mut d = Fake::default();
        d.launch("Alacritty.desktop").unwrap();
        d.windows[0].title = Some("btop".into());
        d.windows[0].id = 57;
        let apps = d.apps().unwrap();
        assert_eq!(
            describe(&Action::Focus { id: 57 }, &d.windows, &apps),
            "focus Terminal — btop"
        );
        let mut chat = Chat::default();
        let count = d.events.len();
        let response = chat.answer(&mut d, "open imaginaryapp").unwrap();
        assert!(!response.contains("Preview"));
        assert_eq!(d.events.len(), count);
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
