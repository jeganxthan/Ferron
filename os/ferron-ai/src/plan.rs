//! Turns a sentence with several commands into typed steps. Every step is understood and
//! checked before the first one runs, and the plan stops at the first step that fails.
//! No model is involved, and only the steps below can run.
use super::{
    Chat, Command, Live, Started, live, matches_app, navigation, tab_name, terminal, window_names,
};
use crate::harness;
use ferron_ai::{Action, App, Desktop, Project, Result, SettingsPage, Target};
use std::time::{Duration, Instant};

/// Large apps need a while to show their window.
const PATIENCE: Duration = Duration::from_secs(12);

#[derive(Debug, PartialEq)]
pub(super) enum Step {
    /// Opens an app, or works on a tab or window.
    Run(Command),
    /// The next step opens the same app with a folder, so it needs no launch of its own.
    Joined,
    Page(SettingsPage),
    Project {
        project: Project,
        app: String,
        app_name: String,
        tab: Option<u8>,
    },
    /// A terminal in a folder.
    Terminal {
        folder: std::path::PathBuf,
        app: String,
        app_name: String,
    },
    /// Two apps side by side. Without `left` it is the window of the step before.
    /// `swap` puts the second app on the left.
    Split {
        left: Option<(String, String)>,
        right: (String, String),
        swap: bool,
    },
    /// Only as the last step, because it needs a yes.
    Close(String),
    /// Another command that the chat knows, such as "focus firefox".
    Phrase(String),
}

#[derive(Debug, PartialEq)]
struct Ask {
    name: String,
    app: Option<String>,
    tab: Option<u8>,
}

/// Reads "open my project", "open the ferron project in vs code" or "open project ferron".
fn project(phrase: &str) -> Option<Ask> {
    let rest = [
        "open ",
        "load ",
        "launch ",
        "start ",
        "go to ",
        "switch to ",
    ]
    .iter()
    .find_map(|p| phrase.strip_prefix(p))?;
    let rest = rest
        .replace(" with ", " in ")
        .replace(" on ", " in ")
        .replace(" using ", " in ");
    let mut parts = rest.split(" in ");
    let words: Vec<_> = parts
        .next()?
        .split(' ')
        .skip_while(|w| {
            matches!(
                *w,
                "my" | "the" | "a" | "our" | "last" | "latest" | "recent" | "current"
            )
        })
        .collect();
    let mark = |w: &&str| matches!(*w, "project" | "repo" | "repository");
    let name = match words.as_slice() {
        [name @ .., last] if mark(last) => name,
        [first, name @ ..] if mark(first) => name,
        _ => return None,
    };
    let mut ask = Ask {
        name: name.join(" "),
        app: None,
        tab: None,
    };
    for part in parts {
        let words: Vec<String> = part.split(' ').map(str::to_owned).collect();
        match live::tab(&words) {
            Some(tab) => ask.tab = Some(tab),
            None if part.ends_with("new window") => {}
            None => ask.app = Some(part.to_owned()),
        }
    }
    Some(ask)
}

#[derive(Debug, PartialEq)]
enum Sides {
    /// The two apps of the steps before.
    Both,
    Apps(Option<String>, String),
    /// The same, with the second app on the left.
    Swapped(Option<String>, String),
}

/// Reads "split with terminal", "split vs code and terminal" or "put terminal next to it".
fn split(phrase: &str) -> Option<Sides> {
    let this = |name: &str| {
        matches!(
            name,
            "" | "it"
                | "this"
                | "this window"
                | "the window"
                | "window"
                | "screen"
                | "the screen"
                | "that"
        )
    };
    let (rest, swap) = [
        (" on the left", true),
        (" on the left side", true),
        (" to the left", true),
        (" on the right", false),
        (" on the right side", false),
        (" to the right", false),
        (" side by side", false),
    ]
    .iter()
    .find_map(|(end, swap)| Some((phrase.strip_suffix(end)?, *swap)))
    .unwrap_or((phrase, false));
    if let Some(rest) = rest
        .strip_prefix("put ")
        .or_else(|| rest.strip_prefix("tile "))
    {
        let (right, left) = rest
            .split_once(" next to ")
            .or_else(|| rest.split_once(" beside "))?;
        if this(right) {
            return None;
        }
        let left = (!this(left)).then(|| left.to_owned());
        return Some(if swap { Sides::Swapped } else { Sides::Apps }(
            left,
            right.to_owned(),
        ));
    }
    let rest = rest.strip_prefix("split ")?;
    if matches!(rest, "them" | "both" | "both windows" | "these" | "the two") {
        return Some(Sides::Both);
    }
    let (left, right) = match rest
        .strip_prefix("with ")
        .or_else(|| rest.strip_prefix("and "))
    {
        Some(right) => ("", right),
        None => rest
            .split_once(" with ")
            .or_else(|| rest.split_once(" and "))?,
    };
    if this(right) {
        return None;
    }
    let left = (!this(left)).then(|| left.to_owned());
    Some(if swap { Sides::Swapped } else { Sides::Apps }(
        left,
        right.to_owned(),
    ))
}

pub(super) fn is_project(phrase: &str) -> bool {
    project(phrase).is_some()
}

/// Commands that must not run while the sentence is still coming.
pub(super) fn later(phrase: &str) -> bool {
    navigation::defer(phrase)
        || project(phrase).is_some()
        || split(phrase).is_some()
        || terminal::parse(phrase).is_some()
}

/// "Open vs code and terminal" opens two apps, unless one app has that name.
pub(super) fn expand(apps: &[App], clauses: Vec<Vec<String>>) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    for clause in clauses {
        let known = |c: &[String]| {
            project(&c.join(" ")).is_some()
                || terminal::parse(&c.join(" ")).is_some()
                || matches!(live::parse(apps, c), Some(Command::Open(open)) if open.complete)
        };
        let opens = matches!(clause[0].as_str(), "open" | "launch" | "start" | "run");
        let parts: Vec<Vec<String>> = clause[1..]
            .split(|w| w == "and")
            .map(|part| [&clause[..1], part].concat())
            .collect();
        if opens && parts.len() > 1 && !known(&clause) && parts.iter().all(|p| known(p)) {
            out.extend(parts);
        } else {
            out.push(clause);
        }
    }
    out
}

fn app(apps: &[App], name: &str) -> Result<(String, String)> {
    let words: Vec<String> = name
        .split(' ')
        .skip_while(|w| matches!(*w, "the" | "my" | "a" | "an" | "new" | "another"))
        .map(str::to_owned)
        .collect();
    let found = live::find(apps, &words)
        .map(|a| vec![a])
        .unwrap_or_else(|| live::kind(apps, &words));
    match found.as_slice() {
        [app] => Ok((app.id.clone(), app.name.clone())),
        [] => Err(format!("I couldn't match “{name}” to an installed app.")),
        many => {
            let names: Vec<_> = many.iter().take(6).map(|a| a.name.as_str()).collect();
            Err(format!(
                "“{name}” could be {}. Please say which one.",
                names.join(", ")
            ))
        }
    }
}

fn is_editor(app: &App) -> bool {
    app.categories
        .iter()
        .any(|c| matches!(c.as_str(), "IDE" | "TextEditor"))
}

pub(super) fn find_project(all: Vec<Project>, name: &str) -> Result<Project> {
    if all.is_empty() {
        return Err("I couldn't find a project folder in your home folder.".into());
    }
    let list = |some: &mut dyn Iterator<Item = &Project>| {
        some.take(6)
            .map(|p| p.name.clone())
            .collect::<Vec<_>>()
            .join(", ")
    };
    if name.is_empty() {
        // The newest one from an editor, or the only one there is.
        return match all.as_slice() {
            [first, ..] if first.recent => Ok(first.clone()),
            [only] => Ok(only.clone()),
            _ => Err(format!(
                "Which project? I found {}. Say “open the {} project”.",
                list(&mut all.iter()),
                all[0].name
            )),
        };
    }
    let key = live::squash(name);
    // "Ferron plugin" also finds "ferron-ai-plugin".
    let parts: Vec<String> = name
        .split(|c: char| !c.is_alphanumeric())
        .map(live::squash)
        .collect();
    for exact in [true, false] {
        let found: Vec<_> = all
            .iter()
            .filter(|p| {
                let own = live::squash(&p.name);
                if exact {
                    own == key
                } else {
                    parts.iter().all(|part| own.contains(part))
                }
            })
            .collect();
        match found.as_slice() {
            [] => {}
            [one] => return Ok((*one).clone()),
            [first, ..] if exact && first.recent => return Ok((*first).clone()),
            _ if exact => {
                let places: Vec<_> = found.iter().map(|p| p.path.display().to_string()).collect();
                return Err(format!(
                    "There is more than one “{name}” project: {}.",
                    places.join(", ")
                ));
            }
            _ => {
                return Err(format!(
                    "Which project? “{name}” matches {}.",
                    list(&mut found.into_iter())
                ));
            }
        }
    }
    Err(format!(
        "I couldn't find a project named “{name}”. I found {}.",
        list(&mut all.iter())
    ))
}

fn step(
    chat: &Chat,
    d: &mut impl Desktop,
    apps: &[App],
    phrase: &str,
    clause: &[String],
    before: &[Step],
) -> Result<Step> {
    // The apps that the steps before open, the newest one last.
    let opened: Vec<(String, String)> = before
        .iter()
        .filter_map(|s| match s {
            Step::Run(Command::Open(open)) => Some((open.id.clone(), open.name.clone())),
            Step::Project { app, app_name, .. } | Step::Terminal { app, app_name, .. } => {
                Some((app.clone(), app_name.clone()))
            }
            _ => None,
        })
        .collect();
    if let Some(ask) = terminal::parse(phrase) {
        if ask.run != terminal::Run::Nothing {
            return Err("Please ask for a command in a terminal on its own.".into());
        }
        let folder = chat.folder(d, ask.folder.as_deref())?;
        let (app, app_name) = app(apps, "terminal")?;
        return Ok(Step::Terminal {
            folder,
            app,
            app_name,
        });
    }
    if phrase.starts_with("run ") && matches!(before.last(), Some(Step::Terminal { .. })) {
        return Err("Please ask for a command in a terminal on its own.".into());
    }
    if let Some(ask) = project(phrase) {
        let (id, app_name) = match &ask.app {
            Some(name) => app(apps, name)?,
            None => {
                let said = opened
                    .iter()
                    .rev()
                    .find(|(id, _)| apps.iter().any(|a| a.id == *id && is_editor(a)));
                let mut ides = apps
                    .iter()
                    .filter(|a| a.categories.iter().any(|c| c == "IDE"));
                match (said, ides.next(), ides.next()) {
                    (Some(said), ..) => said.clone(),
                    (None, Some(one), None) => (one.id.clone(), one.name.clone()),
                    (None, None, _) => return Err("I couldn't find a code editor for it.".into()),
                    _ => return Err("Which editor? Say “open my project in” and its name.".into()),
                }
            }
        };
        let project = find_project(d.projects(), &ask.name)?;
        return Ok(Step::Project {
            project,
            app: id,
            app_name,
            tab: ask.tab,
        });
    }
    if let Some(sides) = split(phrase) {
        let swap = matches!(sides, Sides::Swapped(..));
        let (left, right) = match sides {
            Sides::Both => match opened.as_slice() {
                [.., a, b] => (Some(a.clone()), b.clone()),
                _ => {
                    return Err(
                        "Say which two apps, for example “split Firefox and terminal”.".into(),
                    );
                }
            },
            Sides::Apps(left, right) | Sides::Swapped(left, right) => {
                let right = app(apps, &right)?;
                let left = match left {
                    Some(name) => Some(app(apps, &name)?),
                    // "Open vs code, open terminal and split with terminal" means vs code.
                    None if opened.last() == Some(&right) => {
                        opened.iter().rev().find(|o| **o != right).cloned()
                    }
                    None => None,
                };
                (left, right)
            }
        };
        return Ok(Step::Split { left, right, swap });
    }
    if let Some(query) = navigation::page_query(phrase)
        && let Some(page) = navigation::find_page(d, &query)?
    {
        return Ok(Step::Page(page));
    }
    if let Some(query) = phrase
        .strip_prefix("close ")
        .or_else(|| phrase.strip_prefix("quit "))
    {
        return Ok(Step::Close(query.into()));
    }
    match live::parse(apps, clause) {
        Some(Command::Open(open)) if !open.complete => {}
        Some(command) => return Ok(Step::Run(command)),
        None => {}
    }
    let known = matches!(
        super::desktop_commands::parse(phrase),
        Some(super::CommandKind::Direction { .. } | super::CommandKind::Layout(_))
    );
    if known
        || super::follow_up(phrase, Some(0)).is_ok_and(|a| a.is_some())
        || window_names::focus_query(phrase).is_some()
    {
        return Ok(Step::Phrase(phrase.into()));
    }
    if let Some(name) = ["open ", "launch ", "start ", "run "]
        .iter()
        .find_map(|p| phrase.strip_prefix(p))
    {
        app(apps, name)?;
    }
    Err("I don't know how to do that yet.".into())
}

/// Checks every step. An error comes with the position of its step.
pub(super) fn compile(
    chat: &Chat,
    d: &mut impl Desktop,
    apps: &[App],
    clauses: &[Vec<String>],
) -> std::result::Result<Vec<Step>, (usize, String)> {
    let mut steps = Vec::new();
    for (i, clause) in clauses.iter().enumerate() {
        let phrase = clause.join(" ");
        let next = step(chat, d, apps, &phrase, clause, &steps).map_err(|e| (i, e))?;
        if matches!(next, Step::Close(_)) && i + 1 < clauses.len() {
            return Err((
                i,
                "Closing needs your yes, so it must be the last step.".into(),
            ));
        }
        if let (Step::Project { app, .. }, Some(last)) = (&next, steps.last_mut())
            && matches!(last, Step::Run(Command::Open(open)) if open.id == *app && open.tab.is_none() && !open.fresh)
        {
            *last = Step::Joined;
        }
        steps.push(next);
    }
    Ok(steps)
}

/// What a plan would do, without doing it.
pub(crate) fn preview(d: &mut impl Desktop, text: &str) -> Result<serde_json::Value> {
    let apps = d.apps()?;
    let clauses = expand(&apps, live::clauses(text));
    if clauses.is_empty() {
        return Err("That doesn't start with a command.".into());
    }
    let steps = compile(&Chat::default(), d, &apps, &clauses)
        .map_err(|(i, e)| format!("Step {}, “{}”: {e}", i + 1, clauses[i].join(" ")))?;
    let list: Vec<_> = steps
        .iter()
        .map(|s| match s {
            Step::Run(Command::Open(open)) => format!("Open {}", open.name),
            Step::Run(Command::Tab(tab)) => format!("Go to tab {tab}"),
            Step::Run(Command::Move { tab, .. }) => format!("Move the window to tab {tab}"),
            Step::Run(Command::Window(phrase)) | Step::Phrase(phrase) => phrase.clone(),
            Step::Joined => "Together with the next step".into(),
            Step::Page(page) => format!("Open {} in Ferron Settings", page.name),
            Step::Project {
                project, app_name, ..
            } => {
                format!("Open {} in {app_name}", project.path.display())
            }
            Step::Terminal { folder, .. } => format!("Open a terminal in {}", folder.display()),
            Step::Split { left, right, swap } => format!(
                "Put {} to the {} of {}",
                right.1,
                if *swap { "left" } else { "right" },
                left.as_ref().map_or("that window", |l| l.1.as_str())
            ),
            Step::Close(query) => format!("Ask before closing {query}"),
        })
        .collect();
    Ok(serde_json::json!({"status": "preview", "steps": list}))
}

/// The windows that this plan opened, by app.
#[derive(Default)]
struct Opened {
    windows: Vec<(String, u64)>,
    started: Vec<Started>,
}

impl Chat {
    /// Whether a paused sentence with terminal, project or split steps is ready to run.
    pub(super) fn planned(&mut self, d: &mut impl Desktop, text: &str) -> Result<Live> {
        let mut live = Live::default();
        let clauses = live::clauses(text);
        if !clauses.iter().any(|c| {
            let phrase = c.join(" ");
            project(&phrase).is_some() || split(&phrase).is_some()
        }) || self.pending_scan.is_some()
            || self.pending_close.is_some()
        {
            return Ok(live);
        }
        let apps = d.apps()?;
        let clauses = expand(&apps, clauses);
        live.complete = compile(self, d, &apps, &clauses).is_ok();
        Ok(live)
    }

    /// Runs the steps in order and says what happened.
    pub(super) fn run_plan(
        &mut self,
        d: &mut impl Desktop,
        steps: &[Step],
        clauses: &[Vec<String>],
    ) -> String {
        let mut opened = Opened::default();
        let mut replies = Vec::new();
        for (i, step) in steps.iter().enumerate() {
            let last = i + 1 == steps.len();
            match self.run_step(d, i, step, &clauses[i], last, &mut opened) {
                Ok(reply) if reply.is_empty() => {}
                Ok(reply) => replies.push(reply),
                Err(error) => {
                    // Later steps may depend on this one.
                    replies.push(error);
                    if !last {
                        replies.push(format!("I stopped at step {} of {}.", i + 1, steps.len()));
                    }
                    break;
                }
            }
            if let Some(started) = &self.recent
                && !opened.started.iter().any(|s| s.at == started.at)
            {
                opened.started.push(started.clone());
            }
            if let (Step::Run(Command::Open(open)), Some(id)) = (step, self.last) {
                opened.windows.push((open.id.clone(), id));
            }
        }
        replies.join(" ")
    }

    fn run_step(
        &mut self,
        d: &mut impl Desktop,
        i: usize,
        step: &Step,
        clause: &[String],
        last: bool,
        opened: &mut Opened,
    ) -> Result<String> {
        match step {
            Step::Run(command) => match (command, self.started.get(i)) {
                (Command::Open(_), _) => self.step(d, i, command, clause),
                (_, Some(s)) if s.key == clause.join(" ") => Ok(s.reply.clone()),
                _ => self.step(d, i, command, clause),
            },
            Step::Joined => {
                // It can be running already, if it was heard before the rest.
                self.recent = self.started.get(i).cloned();
                self.last = None;
                Ok(String::new())
            }
            Step::Page(page) => self.settings(d, page),
            Step::Close(query) => self.request_close(d, query),
            Step::Terminal { folder, .. } => self.start_terminal(d, folder, None),
            Step::Phrase(phrase) => self.turn(d, phrase),
            Step::Project {
                project,
                app,
                app_name,
                tab,
            } => {
                let early = self.recent.take().filter(|s| s.key == *app);
                let (started, here) = open_project(d, project, app, early)?;
                self.last_folder = Some(project.path.clone());
                let what = format!("{} in {app_name}", project.name);
                self.last = None;
                if last && tab.is_none() {
                    self.recent = Some(started);
                    return Ok(format!("Opening {what}."));
                }
                let id = project_window(d, &started, &project.name, here)?.ok_or_else(|| {
                    format!("I asked for {what}, but its window didn't appear in time.")
                })?;
                self.last = Some(id);
                opened.windows.push((app.clone(), id));
                Ok(match tab {
                    Some(tab) => {
                        let got = harness::move_to(d, id, *tab)?;
                        format!("Opened {what} in {}.", tab_name(*tab, got))
                    }
                    None => format!("Opened {what}."),
                })
            }
            Step::Split { left, right, swap } => {
                let id = match left {
                    Some((app, name)) => window_for(d, app, name, None, opened)?,
                    None => match self.recent.take() {
                        Some(started) => started
                            .wait(d, PATIENCE)?
                            .ok_or("The window to split didn't appear in time.")?,
                        None => {
                            let ws = d.windows()?;
                            self.last
                                .filter(|id| ws.iter().any(|w| w.id == *id))
                                .or_else(|| ws.iter().find(|w| w.focused).map(|w| w.id))
                                .ok_or("Open a window to split first.")?
                        }
                    },
                };
                let other = window_for(d, &right.0, &right.1, Some(id), opened)?;
                self.recent = None;
                harness::execute(
                    d,
                    if *swap {
                        Action::Split {
                            left: other,
                            right: id,
                        }
                    } else {
                        Action::Split {
                            left: id,
                            right: other,
                        }
                    },
                    super::EXECUTE,
                )?;
                self.last = Some(id);
                let apps = d.apps().unwrap_or_default();
                let ws = d.windows()?;
                let label = ws
                    .iter()
                    .find(|w| w.id == id)
                    .map(|w| window_names::label(w, &apps));
                Ok(format!(
                    "{} and {} are side by side.",
                    label.ok_or("The window closed.")?,
                    right.1
                ))
            }
        }
    }
}

/// Opens the folder. Returns the launch, and the window that it takes over if there is one.
fn open_project(
    d: &mut impl Desktop,
    project: &Project,
    app: &str,
    early: Option<Started>,
) -> Result<(Started, Option<u64>)> {
    let class = d
        .apps()?
        .into_iter()
        .find(|a| a.id == app)
        .and_then(|a| a.startup_wm_class);
    // An app that was started for this sentence shows an empty window. Use that one.
    let mut here = None;
    if let Some(early) = early
        && let Some(id) = early.wait(d, PATIENCE)?
        && !early.before.contains(&id)
    {
        let own = d
            .windows()?
            .iter()
            .filter(|w| belongs(w, app, class.as_deref()))
            .count();
        here = (own == 1).then_some(id);
    }
    let before = d.windows()?.iter().map(|w| w.id).collect();
    d.open_folder(app, &project.path, here.is_some())?;
    let started = Started {
        key: app.into(),
        before,
        fresh: false,
        class,
        at: Instant::now(),
        tab: None,
        reply: String::new(),
    };
    Ok((started, here))
}

fn belongs(w: &Target, app: &str, class: Option<&str>) -> bool {
    matches_app(app, w) || class.is_some_and(|class| matches_app(class, w))
}

/// The window that shows the project: a new one, or one that had it open before.
fn project_window(
    d: &mut impl Desktop,
    s: &Started,
    name: &str,
    here: Option<u64>,
) -> Result<Option<u64>> {
    loop {
        let ws = d.windows()?;
        let mut own = ws.iter().filter(|w| belongs(w, &s.key, s.class.as_deref()));
        let shows = |w: &Target| {
            w.title.as_deref().is_some_and(|t| {
                t.split(" - ")
                    .any(|part| part.trim().eq_ignore_ascii_case(name))
            })
        };
        if let Some(w) = own.find(|w| !s.before.contains(&w.id) || w.focused && shows(w)) {
            return Ok(Some(w.id));
        }
        if s.at.elapsed()
            >= if here.is_some() {
                Duration::from_secs(5)
            } else {
                PATIENCE
            }
        {
            return Ok(here.filter(|id| ws.iter().any(|w| w.id == *id)));
        }
        std::thread::sleep(Duration::from_millis(60));
    }
}

/// A window of an app for a split: the one from this plan, a free one on the same tab, or a new one.
fn window_for(
    d: &mut impl Desktop,
    app: &str,
    name: &str,
    near: Option<u64>,
    opened: &Opened,
) -> Result<u64> {
    let late = || format!("{name}'s window didn't appear in time, so I didn't split.");
    let other = |id: &u64| Some(*id) != near;
    let ws = d.windows()?;
    let made = opened
        .windows
        .iter()
        .rev()
        .filter(|(a, _)| a == app)
        .map(|(_, id)| *id);
    let mut id = made
        .into_iter()
        .find(|id| other(id) && ws.iter().any(|w| w.id == *id));
    if id.is_none()
        && let Some(started) = opened.started.iter().rev().find(|s| s.key == app)
    {
        id = Some(started.wait(d, PATIENCE)?.ok_or_else(late)?).filter(other);
    }
    let here = ws
        .iter()
        .find(|w| near.map_or(w.focused, |id| w.id == id))
        .and_then(|w| w.workspace);
    if id.is_none() {
        let class = d
            .apps()?
            .into_iter()
            .find(|a| a.id == app)
            .and_then(|a| a.startup_wm_class);
        let alone = |w: &Target| {
            w.floating
                || !ws
                    .iter()
                    .any(|o| o.id != w.id && o.workspace == w.workspace && o.column == w.column)
        };
        id = ws
            .iter()
            .filter(|w| belongs(w, app, class.as_deref()) && other(&w.id) && !w.minimized)
            .filter(|w| here.is_none() || w.workspace == here)
            .filter(|w| alone(w))
            .max_by_key(|w| w.focused)
            .map(|w| w.id);
    }
    let id = match id {
        Some(id) => id,
        None => Started::start(d, app, true)?
            .wait(d, PATIENCE)?
            .ok_or_else(late)?,
    };
    if near.is_some()
        && let Some(workspace) = here
    {
        harness::bring(d, id, workspace)?;
    }
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_project_phrases() {
        let ask = |name: &str, app: Option<&str>, tab| {
            Some(Ask {
                name: name.into(),
                app: app.map(Into::into),
                tab,
            })
        };
        assert_eq!(project("open my project"), ask("", None, None));
        assert_eq!(project("load my project"), ask("", None, None));
        assert_eq!(
            project("open the ferron shell project"),
            ask("ferron shell", None, None)
        );
        assert_eq!(
            project("open project ferron in vs code"),
            ask("ferron", Some("vs code"), None)
        );
        assert_eq!(
            project("open my project in vs code in tab 2"),
            ask("", Some("vs code"), Some(2))
        );
        for text in [
            "open vs code",
            "close my project",
            "open my projects",
            "explain my project",
        ] {
            assert_eq!(project(text), None, "{text}");
        }
    }

    #[test]
    fn reads_split_phrases() {
        let apps =
            |left: Option<&str>, right: &str| Some(Sides::Apps(left.map(Into::into), right.into()));
        assert_eq!(split("split with terminal"), apps(None, "terminal"));
        assert_eq!(
            split("split the screen with terminal"),
            apps(None, "terminal")
        );
        assert_eq!(
            split("split vs code and terminal side by side"),
            apps(Some("vs code"), "terminal")
        );
        assert_eq!(
            split("split vs code with terminal on the left"),
            Some(Sides::Swapped(Some("vs code".into()), "terminal".into()))
        );
        assert_eq!(
            split("split with terminal on the left"),
            Some(Sides::Swapped(None, "terminal".into()))
        );
        assert_eq!(split("put terminal next to it"), apps(None, "terminal"));
        assert_eq!(split("split them"), Some(Sides::Both));
        for text in ["split", "split with", "split left", "put it on tab 2"] {
            assert_eq!(split(text), None, "{text}");
        }
    }

    #[test]
    fn picks_a_project_or_asks() {
        let project = |name: &str, recent| Project {
            name: name.into(),
            path: format!("/home/{name}").into(),
            recent,
        };
        let all = || {
            vec![
                project("site", true),
                project("ferron-shell", false),
                project("ferron-os", false),
            ]
        };
        assert_eq!(find_project(all(), "").unwrap().name, "site");
        assert_eq!(
            find_project(all(), "ferron shell").unwrap().name,
            "ferron-shell"
        );
        assert_eq!(find_project(all(), "shell").unwrap().name, "ferron-shell");
        assert_eq!(find_project(all(), "os ferron").unwrap().name, "ferron-os");
        assert!(
            find_project(all(), "ferron")
                .unwrap_err()
                .contains("ferron-shell, ferron-os")
        );
        assert!(
            find_project(all(), "music")
                .unwrap_err()
                .contains("couldn't find")
        );
        assert!(
            find_project(all().split_off(1), "")
                .unwrap_err()
                .starts_with("Which project?")
        );
        assert!(find_project(Vec::new(), "").is_err());
    }
}
