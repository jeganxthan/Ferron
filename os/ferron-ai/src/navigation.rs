//! Whole requests only. Never pass user text as a command-line flag.
use super::{Chat, Started, live, window_names};
use crate::harness;
use ferron_ai::{Action, Desktop, Mode, Result, SettingsPage, Target};
use std::time::{Duration, Instant};

pub(super) struct Pending {
    window: Target,
    label: String,
    at: Instant,
}

/// Reads "open top bar settings", "open sound in settings" or "open settings wifi".
pub(super) fn page_query(request: &str) -> Option<String> {
    let request = ["open ", "go to ", "show ", "launch "]
        .iter()
        .find_map(|p| request.strip_prefix(p))?;
    let request = request.strip_prefix("me ").unwrap_or(request);
    let request = request.strip_prefix("the ").unwrap_or(request);
    let name = [" in ferron settings", " in settings", " settings"]
        .iter()
        .find_map(|p| request.strip_suffix(p))
        .or_else(|| {
            ["ferron settings ", "settings "]
                .iter()
                .find_map(|p| request.strip_prefix(p))
        })?;
    let name = name
        .trim_start_matches("the ")
        .trim_end_matches(" page")
        .trim_end_matches(" tab");
    (!matches!(name, "" | "ferron" | "system" | "the" | "my")).then(|| name.to_owned())
}

/// Finds a page in the list that Ferron Settings gives, so new pages work at once.
pub(super) fn find_page(d: &mut impl Desktop, query: &str) -> Result<Option<SettingsPage>> {
    let key = |s: &str| live::squash(&s.replace('&', "")).replace("and", "");
    let query_key = key(query);
    let pages = d.settings_pages()?;
    if let Some(page) = pages.iter().find(|p| {
        // "Displays" and "display" are the same page.
        std::iter::once(&p.name)
            .chain(&p.names)
            .any(|n| key(n).trim_end_matches('s') == query_key.trim_end_matches('s'))
    }) {
        return Ok(Some(page.clone()));
    }
    let found: Vec<_> = pages
        .iter()
        .filter(|p| p.keywords.iter().any(|k| key(k) == query_key))
        .collect();
    match found.as_slice() {
        [] => Ok(None),
        [page] => Ok(Some((*page).clone())),
        many => {
            let names: Vec<_> = many.iter().map(|p| p.name.as_str()).collect();
            Err(format!(
                "“{query}” is in {}. Say which one to open.",
                names.join(" and ")
            ))
        }
    }
}

pub(super) fn defer(phrase: &str) -> bool {
    phrase.starts_with("close ")
        || phrase.starts_with("quit ")
        || page_query(phrase).is_some()
        || matches!(phrase, "open settings" | "open ferron settings")
}

impl Chat {
    pub(super) fn navigation(
        &mut self,
        d: &mut impl Desktop,
        text: &str,
    ) -> Option<Result<String>> {
        if let Some(p) = self.pending_close.take() {
            match text.trim().to_lowercase().trim_end_matches(['.', '!', '?']) {
                "yes" | "confirm" | "yes close it" | "close it" | "confirm close" => {
                    return Some(self.confirm_close(d, p));
                }
                "no" | "cancel" | "stop" => {
                    return Some(Ok("Cancelled. No window was closed.".into()));
                }
                _ => {}
            }
        }
        let clauses = live::clauses(text);
        let [words] = clauses.as_slice() else {
            return None;
        };
        let phrase = words.join(" ");
        if let Some(query) = page_query(&phrase) {
            match find_page(d, &query) {
                Ok(Some(page)) => return Some(self.settings(d, &page)),
                // It can be an app with such a name.
                Ok(None) => return None,
                Err(error) => return Some(Err(error)),
            }
        }
        let query = phrase
            .strip_prefix("close ")
            .or_else(|| phrase.strip_prefix("quit "))?;
        Some(self.request_close(d, query))
    }

    pub(super) fn settings(&mut self, d: &mut impl Desktop, page: &SettingsPage) -> Result<String> {
        let before = d.windows()?.iter().map(|w| w.id).collect();
        d.settings_page(&page.flag)?;
        self.last = None;
        self.recent = Some(Started {
            key: "ferron-settings-cpui.desktop".into(),
            before,
            fresh: false,
            class: None,
            at: Instant::now(),
            tab: None,
            reply: String::new(),
        });
        Ok(format!("Opening {} in Ferron Settings.", page.name))
    }

    pub(super) fn request_close(&mut self, d: &mut impl Desktop, query: &str) -> Result<String> {
        if query == "it" {
            self.find_last(d)?;
        }
        let ws = d.windows()?;
        let apps = d.apps().unwrap_or_default();
        let focused = || ws.iter().find(|w| w.focused).map(|w| w.id);
        let id = match query {
            "it" => self
                .last
                .or_else(focused)
                .ok_or("Which window should I close?")?,
            "this" | "this window" | "this app" | "current window" | "the current window"
            | "window" => focused().ok_or("No focused window.")?,
            other => {
                let name = other.strip_prefix("the ").unwrap_or(other);
                window_names::choose(name, &ws, &apps, self.last).or_else(|err| {
                    // Wine often exposes a concatenated executable name as the app ID.
                    let compact = |s: &str| {
                        s.to_lowercase()
                            .trim_end_matches(".exe")
                            .chars()
                            .filter(|c| c.is_alphanumeric())
                            .collect::<String>()
                    };
                    let key = compact(name);
                    if key.is_empty() {
                        return Err(err);
                    }
                    let exact: Vec<_> = ws
                        .iter()
                        .filter(|w| {
                            [w.title.as_deref(), w.app_id.as_deref()]
                                .into_iter()
                                .flatten()
                                .any(|value| {
                                    let value = compact(value);
                                    value == key
                                        || value.strip_prefix(&key).is_some_and(|tail| {
                                            matches!(tail, "launcher" | "gameslauncher")
                                        })
                                })
                        })
                        .collect();
                    match exact.as_slice() {
                        [w] => Ok(w.id),
                        _ => Err(err),
                    }
                })?
            }
        };
        let window = ws
            .into_iter()
            .find(|w| w.id == id)
            .ok_or("That window is no longer open.")?;
        let label = window_names::label(&window, &apps);
        let reply = format!("Close {label}? Say yes or cancel.");
        self.pending_close = Some(Pending {
            window,
            label,
            at: Instant::now(),
        });
        Ok(reply)
    }
    fn confirm_close(&mut self, d: &mut impl Desktop, p: Pending) -> Result<String> {
        let id = p.window.id;
        if p.at.elapsed() > Duration::from_secs(30)
            || !d
                .windows()?
                .iter()
                .any(|w| w.id == id && w.app_id == p.window.app_id && w.title == p.window.title)
        {
            return Err("The window changed or confirmation expired. Please ask again.".into());
        }
        let outcome = harness::execute(
            d,
            Action::Close { id },
            Mode::Execute {
                confirmed_close: Some(id),
            },
        )?;
        if outcome.verified == Some(true) {
            if self.last == Some(id) {
                self.last = None;
            }
            Ok(format!("Closed {}.", p.label))
        } else {
            Ok(format!(
                "{} is still open. Check for a save or exit prompt.",
                p.label
            ))
        }
    }
}
