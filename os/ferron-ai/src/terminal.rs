//! "Open terminal in path jsip and run npm start". Only words that the user gave can run,
//! never text from a model, a web page or a plugin.
use super::{Chat, Started, live, operations};
use ferron_ai::{Desktop, Result};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug, PartialEq)]
pub(super) enum Run {
    Nothing,
    /// "Run this command", without saying which.
    Unknown,
    Text(String),
}

#[derive(Debug, PartialEq)]
pub(super) struct Ask {
    pub folder: Option<String>,
    pub run: Run,
}

/// A command that waits for its text or for a yes.
pub(super) struct Pending {
    folder: PathBuf,
    command: Option<String>,
    at: Instant,
}

/// Removes the first of some whole words from the start. Both texts have the same length.
fn eat<'a>(text: &mut &'a str, words: &[&str]) -> bool {
    let trimmed = text.trim_start();
    let found = words.iter().find(|w| {
        trimmed
            .get(..w.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(w))
            && trimmed[w.len()..]
                .chars()
                .next()
                .is_none_or(|c| c.is_whitespace() || matches!(c, ',' | ':' | '.'))
    });
    if let Some(word) = found {
        *text = &trimmed[word.len()..];
    }
    found.is_some()
}

/// The case of the text is kept, because commands need it.
pub(super) fn parse(text: &str) -> Option<Ask> {
    let mut rest = text.trim();
    while eat(
        &mut rest,
        &[
            "please",
            "can you",
            "could you",
            "hey",
            "ferron",
            "ok",
            "okay",
            "now",
        ],
    ) {
        rest = rest.trim_start_matches(',');
    }
    if !eat(&mut rest, &["open", "launch", "start", "go to"]) {
        return None;
    }
    let lower = rest.to_ascii_lowercase();
    // "Open jsip in the terminal" names the folder first.
    let turned = [" in the terminal", " in a terminal", " in terminal"]
        .iter()
        .find_map(|p| Some((lower.find(p)?, p.len())))
        .filter(|(at, _)| {
            !lower[..*at]
                .trim_start_matches([' '])
                .starts_with("terminal")
                && !lower[..*at].contains(" and ")
        });
    let (mut name, mut after) = ("", rest);
    if let Some((at, length)) = turned {
        name = rest[..at].trim();
        after = &rest[at + length..];
        if !after.is_empty() && !after.starts_with([' ', ',', '.']) {
            return None;
        }
    } else {
        while eat(&mut after, &["a", "the", "new", "another", "my"]) {}
        if !eat(&mut after, &["terminal", "the terminal"]) {
            return None;
        }
    }
    // Where the command starts.
    let lower = after.to_ascii_lowercase();
    let verb = [" run", " execute", " type"]
        .iter()
        .filter_map(|v| {
            let at = lower
                .find(&format!("{v} "))
                .or_else(|| lower.ends_with(v).then(|| lower.len() - v.len()))?;
            Some((at, v.len()))
        })
        .min();
    let (place, run) = match verb {
        None => (after, Run::Nothing),
        Some((at, length)) => {
            let mut command = &after[at + length..];
            eat(&mut command, &["this", "the", "a"]);
            eat(&mut command, &["command"]);
            let command = command
                .trim_start_matches([':', ',', ' '])
                .trim()
                .trim_matches(['"', '“', '”', '`'])
                .trim();
            // Speech models end a sentence with a dot. "cargo add ." and "ls .." keep theirs.
            let command = command
                .strip_suffix('.')
                .filter(|c| c.ends_with(|c: char| c.is_alphanumeric()))
                .unwrap_or(command);
            (
                &after[..at],
                if command.is_empty() {
                    Run::Unknown
                } else {
                    Run::Text(command.into())
                },
            )
        }
    };
    let mut place = place.trim().trim_end_matches([',', '.', '?', '!']).trim();
    for end in [" and then", " and", " then"] {
        place = place.strip_suffix(end).unwrap_or(place);
    }
    let mut place = if matches!(place, "and" | "then" | "and then") {
        ""
    } else {
        place.trim_end_matches(',')
    };
    if turned.is_none() {
        let said = eat(
            &mut place,
            &["in", "at", "on", "from", "inside", "to", "into"],
        );
        if !said && !place.trim().is_empty() {
            return None;
        }
        name = place;
    } else if !place.is_empty() {
        return None;
    }
    while eat(
        &mut name,
        &[
            "the",
            "my",
            "path",
            "folder",
            "directory",
            "dir",
            "location",
            "of",
        ],
    ) {}
    let mut name = name.trim();
    for end in [" folder", " directory", " path", " dir"] {
        if name.to_ascii_lowercase().ends_with(end) {
            name = name[..name.len() - end.len()].trim();
        }
    }
    let name = name.trim_matches(['"', '“', '”', '`']);
    let lower = name.to_ascii_lowercase();
    let words: Vec<String> = lower.split_whitespace().map(str::to_owned).collect();
    // Tabs, monitors and further steps belong to the other commands.
    if live::tab(&words).is_some()
        || words.iter().any(|w| {
            matches!(
                w.as_str(),
                "window" | "monitor" | "screen" | "display" | "tab" | "workspace"
            )
        })
        || lower.contains(" and ")
        || lower.contains(", ")
        || name.is_empty() && run == Run::Nothing
    {
        return None;
    }
    Some(Ask {
        folder: (!name.is_empty()).then(|| name.to_owned()),
        run,
    })
}

/// Commands that change more than their own output, or that do several things.
fn risky(command: &str) -> bool {
    command.contains([';', '|', '&', '>', '<', '$', '`', '(', '{', '\n'])
        || command.split_whitespace().any(|w| {
            let w = w
                .rsplit('/')
                .next()
                .unwrap_or(w)
                .trim_start_matches('-')
                .to_ascii_lowercase();
            w.starts_with("mkfs")
                || matches!(
                    w.as_str(),
                    "rm" | "rmdir"
                        | "unlink"
                        | "sudo"
                        | "su"
                        | "doas"
                        | "pkexec"
                        | "run0"
                        | "dd"
                        | "shred"
                        | "wipefs"
                        | "fdisk"
                        | "parted"
                        | "truncate"
                        | "chmod"
                        | "chown"
                        | "mv"
                        | "kill"
                        | "killall"
                        | "pkill"
                        | "shutdown"
                        | "reboot"
                        | "poweroff"
                        | "halt"
                        | "systemctl"
                        | "dnf"
                        | "apt"
                        | "rpm"
                        | "flatpak"
                        | "curl"
                        | "wget"
                        | "eval"
                        | "exec"
                        | "bash"
                        | "sh"
                        | "zsh"
                        | "xargs"
                        | "env"
                        | "force"
                        | "f"
                        | "hard"
                        | "reset"
                        | "clean"
                        | "push"
                        | "delete"
                        | "remove"
                        | "uninstall"
                        | "prune"
                        | "drop"
                        | "destroy"
                        | "publish"
                        | "restore"
                        | "checkout"
                        | "stash"
                        | "c"
                        | "e"
                )
        })
}

fn short(folder: &Path) -> String {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home.as_deref().and_then(|h| folder.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "your home folder".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => folder.display().to_string(),
    }
}

/// "The docs folder" is "docs".
fn bare(name: &str) -> &str {
    let mut name = name.trim();
    while eat(
        &mut name,
        &["the", "my", "path", "folder", "directory", "of"],
    ) {}
    let mut name = name.trim();
    for end in [" folder", " directory", " path"] {
        if name.to_ascii_lowercase().ends_with(end) {
            name = name[..name.len() - end.len()].trim();
        }
    }
    name
}

pub(super) struct FolderChoice {
    paths: Vec<PathBuf>,
    run: Run,
    at: Instant,
}

fn choices(paths: &[PathBuf]) -> String {
    let mut reply = String::from("Which folder should I use? Reply with its number or path.");
    for (i, path) in paths.iter().take(10).enumerate() {
        reply.push_str(&format!("\n{}. {}", i + 1, short(path)));
    }
    if paths.len() > 10 {
        reply.push_str(&format!(
            "\n{} more matches. Give the full path to narrow it down.",
            paths.len() - 10
        ));
    }
    reply
}

fn selection(text: &str) -> Option<usize> {
    let lower = text.trim().to_ascii_lowercase();
    let mut input = lower.trim_end_matches(['.', '!', '?']);
    while eat(&mut input, &["the", "number", "option", "folder"]) {}
    let input = input.trim().trim_end_matches(" one");
    match input {
        "first" | "one" | "1st" => Some(1),
        "second" | "two" | "2nd" => Some(2),
        "third" | "three" | "3rd" => Some(3),
        "fourth" | "four" => Some(4),
        "fifth" | "five" => Some(5),
        "sixth" | "six" => Some(6),
        "seventh" | "seven" => Some(7),
        "eighth" | "eight" => Some(8),
        "ninth" | "nine" => Some(9),
        "tenth" | "ten" => Some(10),
        _ => input.parse().ok(),
    }
}

impl Chat {
    pub(super) fn terminal(&mut self, d: &mut impl Desktop, text: &str) -> Option<Result<String>> {
        if let Some(choice) = self.pending_folder.take()
            && choice.at.elapsed() < Duration::from_secs(120)
        {
            let input = text.trim();
            if matches!(
                input.to_ascii_lowercase().trim_end_matches(['.', '!']),
                "cancel" | "stop" | "no" | "never mind"
            ) {
                return Some(Ok("Cancelled. Nothing ran.".into()));
            }
            let number = selection(input);
            let selected = number
                .and_then(|n| n.checked_sub(1))
                .filter(|&i| i < 10)
                .and_then(|i| choice.paths.get(i))
                .or_else(|| {
                    choice
                        .paths
                        .iter()
                        .find(|p| p.as_path() == Path::new(input) || short(p) == input)
                });
            if let Some(folder) = selected {
                return self.launch_in(d, folder.clone(), choice.run);
            }
            if number.is_some() || input.starts_with(['/', '~']) {
                let prompt = choices(&choice.paths);
                self.pending_folder = Some(choice);
                return Some(Ok(prompt));
            }
        }
        if let Some(mut wait) = self.pending_run.take()
            && wait.at.elapsed() < Duration::from_secs(120)
        {
            let plain = text.trim().to_lowercase();
            let plain = plain.trim_end_matches(['.', '!', '?']);
            if matches!(plain, "no" | "cancel" | "stop" | "nothing" | "never mind") {
                return Some(Ok("Cancelled. Nothing ran.".into()));
            }
            if let Some(command) = &wait.command {
                if matches!(
                    plain,
                    "yes" | "confirm" | "run it" | "yes run it" | "yes please"
                ) {
                    return Some(self.start_terminal(d, &wait.folder, Some(command)));
                }
            } else {
                let mut command = text.trim();
                let said = eat(&mut command, &["run", "execute", "type"]);
                let command = command.trim().trim_matches(['"', '“', '”', '`']);
                // "Open firefox" is for the desktop, not for the terminal.
                if !command.is_empty() && (said || live::clauses(text).is_empty()) {
                    if risky(command) {
                        let question = confirm(command, &wait.folder);
                        wait.command = Some(command.into());
                        wait.at = Instant::now();
                        self.pending_run = Some(wait);
                        return Some(Ok(question));
                    }
                    return Some(self.start_terminal(d, &wait.folder, Some(command)));
                }
            }
        }
        if operations::parse(text).is_some() {
            return None;
        }
        let ask = parse(text)?;
        let mut paths = match self.folder_candidates(d, ask.folder.as_deref()) {
            Ok(paths) => paths,
            Err(error) => return Some(Err(error)),
        };
        if paths.len() > 1 {
            let prompt = choices(&paths);
            self.pending_folder = Some(FolderChoice {
                paths,
                run: ask.run,
                at: Instant::now(),
            });
            return Some(Ok(prompt));
        }
        self.launch_in(d, paths.pop()?, ask.run)
    }

    fn launch_in(
        &mut self,
        d: &mut impl Desktop,
        folder: PathBuf,
        run: Run,
    ) -> Option<Result<String>> {
        let command = match run {
            Run::Nothing => return Some(self.start_terminal(d, &folder, None)),
            Run::Text(command) if !risky(&command) => {
                return Some(self.start_terminal(d, &folder, Some(&command)));
            }
            Run::Text(command) => Some(command),
            Run::Unknown => None,
        };
        let question = match &command {
            Some(command) => confirm(command, &folder),
            None => format!("Which command should I run in {}?", short(&folder)),
        };
        self.pending_run = Some(Pending {
            folder,
            command,
            at: Instant::now(),
        });
        Some(Ok(question))
    }

    /// Finds a folder by name. "There" is the last one that was used.
    pub(super) fn folder(&self, d: &mut impl Desktop, name: Option<&str>) -> Result<PathBuf> {
        let paths = self.folder_candidates(d, name)?;
        match paths.as_slice() {
            [one] => Ok(one.clone()),
            _ => Err(format!(
                "Several folders match. Repeat the request with a full path.\n{}",
                choices(&paths)
            )),
        }
    }

    fn folder_candidates(&self, d: &mut impl Desktop, name: Option<&str>) -> Result<Vec<PathBuf>> {
        let home = || {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .ok_or("No home folder.")
        };
        let Some(name) = name else {
            return Ok(vec![home()?]);
        };
        let lower = name.to_lowercase();
        if matches!(
            lower.as_str(),
            "there" | "here" | "it" | "same" | "the same" | "that" | "same place"
        ) {
            return self
                .last_folder
                .clone()
                .map(|p| vec![p])
                .ok_or_else(|| "Which folder? Please say its name.".into());
        }
        if matches!(lower.as_str(), "home" | "~") {
            return Ok(vec![home()?]);
        }
        if name.contains('/') {
            let paths = d.folders(name, None);
            return if paths.is_empty() {
                Err(format!("I couldn't find the folder “{name}”."))
            } else {
                Ok(paths)
            };
        }
        let project = lower
            .strip_suffix(" project")
            .or_else(|| lower.strip_prefix("project "));
        if let Some(name) = project.or((lower == "project").then_some("")) {
            return super::plan::find_project(d.projects(), name).map(|p| vec![p.path]);
        }
        let mut found = d.folders(name, None);
        // "Docs inside the aether folder". A folder with the whole name comes first.
        let nested = [" inside ", " within ", " under ", " in ", " of ", " from "]
            .iter()
            .find_map(|p| lower.find(p).map(|at| (&name[..at], &name[at + p.len()..])));
        if found.is_empty()
            && lower.len() == name.len()
            && let Some((child, parent)) = nested
        {
            let parent = self.folder(d, Some(bare(parent)))?;
            let child = bare(child);
            found = d.folders(child, Some(&parent));
            if found.is_empty() {
                return Err(format!(
                    "I couldn't find a folder named “{child}” in {}.",
                    short(&parent)
                ));
            }
        }
        if found.is_empty() {
            return Err(format!(
                "I couldn't find a folder named “{name}” in your home folder."
            ));
        }
        Ok(found)
    }

    pub(super) fn start_terminal(
        &mut self,
        d: &mut impl Desktop,
        folder: &Path,
        command: Option<&str>,
    ) -> Result<String> {
        let apps = d.apps()?;
        let app = live::find(&apps, &["terminal".into()])
            .or_else(|| {
                live::kind(&apps, &["terminalemulator".into()])
                    .into_iter()
                    .next()
            })
            .ok_or("I couldn't find a terminal app.")?;
        let started = Started {
            key: app.id.clone(),
            before: d.windows()?.iter().map(|w| w.id).collect(),
            fresh: true,
            class: app.startup_wm_class.clone(),
            at: Instant::now(),
            tab: None,
            reply: String::new(),
        };
        d.open_terminal(&app.id, folder, command)?;
        self.last = None;
        self.recent = Some(started);
        self.last_folder = Some(folder.into());
        Ok(match command {
            Some(command) => format!("Running “{command}” in {}.", short(folder)),
            None => format!("Opening a terminal in {}.", short(folder)),
        })
    }
}

fn confirm(command: &str, folder: &Path) -> String {
    format!("Run “{command}” in {}? Say yes or cancel.", short(folder))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_folder_and_the_command() {
        let ask = |folder: Option<&str>, run: Run| {
            Some(Ask {
                folder: folder.map(Into::into),
                run,
            })
        };
        let text = |s: &str| Run::Text(s.into());
        assert_eq!(
            parse("open terminal in path jsip and run this command"),
            ask(Some("jsip"), Run::Unknown)
        );
        assert_eq!(
            parse("Open a terminal in the JSIP folder, and run npm start."),
            ask(Some("JSIP"), text("npm start"))
        );
        assert_eq!(
            parse("open terminal in jsip and run this command: cargo run --bin MyApp"),
            ask(Some("jsip"), text("cargo run --bin MyApp"))
        );
        assert_eq!(
            parse("open terminal at ~/Desktop/jsip then run `ls ..`"),
            ask(Some("~/Desktop/jsip"), text("ls .."))
        );
        assert_eq!(
            parse("please open jsip mobile in the terminal"),
            ask(Some("jsip mobile"), Run::Nothing)
        );
        assert_eq!(parse("open terminal and run htop"), ask(None, text("htop")));
        assert_eq!(parse("open terminal there"), None);
        assert_eq!(
            parse("open terminal in there"),
            ask(Some("there"), Run::Nothing)
        );
        for text in [
            "open terminal",
            "open a new terminal",
            "open terminal in tab 2",
            "open terminal on the second screen",
            "open terminal in a new window",
            "open terminal in jsip and split with firefox",
            "close terminal",
            "how do I open terminal in jsip",
            "open terminator in jsip",
            "open firefox",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn risky_commands_need_a_yes() {
        for c in [
            "rm -rf .",
            "sudo dnf update",
            "git push -f",
            "ls; reboot",
            "echo a > b",
            "/bin/rm x",
            "git reset --hard",
            "find . -delete",
            "bash -c ls",
        ] {
            assert!(risky(c), "{c}");
        }
        for c in [
            "npm start",
            "cargo run --release",
            "git status",
            "ls -la",
            "python3 main.py",
        ] {
            assert!(!risky(c), "{c}");
        }
    }
}
