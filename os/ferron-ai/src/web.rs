//! Opens Ferron Browser and searches or opens a site in it.
//! Only the user's own words get here, never text from a page or a model.
use super::{Chat, EXECUTE, memory};
use crate::harness;
use ferron_ai::{Action, BROWSER, Desktop, Result};

/// The results page that Ferron Browser also uses for its address field. It needs no scripts.
const SEARCH: &str = "https://html.duckduckgo.com/html/";

#[derive(Debug, PartialEq)]
pub(super) enum Ask<'a> {
    Open,
    /// The words to search for. Empty if they are still missing.
    Search(&'a str),
    Site(&'a str),
}

/// The text after `word`, which must end there.
fn after<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let start = text.get(..word.len()).filter(|s| s.eq_ignore_ascii_case(word))?;
    let rest = &text[start.len()..];
    (rest.is_empty() || rest.starts_with([' ', ',', '.', '!', '?'])).then(|| rest.trim_start_matches([' ', ',', '.']))
}

fn after_any<'a>(text: &'a str, words: &[&str]) -> Option<&'a str> {
    words.iter().find_map(|word| after(text, word))
}

/// "The browser", "this browser" or "Ferron Browser". Other browsers are apps like any other.
fn browser(text: &str) -> Option<&str> {
    let text = after_any(text, &["up"]).unwrap_or(text);
    let text = after_any(text, &["the", "this", "my", "your", "a"]).unwrap_or(text);
    after_any(text, &["ferron browser", "web browser", "browser"])
}

/// The text before "in the browser" at its end.
fn before_browser(text: &str) -> Option<&str> {
    let lower = text.to_ascii_lowercase();
    [" in ", " on ", " using ", " with "]
        .iter()
        .filter_map(|word| lower.rfind(word).map(|at| (at, at + word.len())))
        .find(|(_, end)| browser(&text[*end..]).is_some_and(str::is_empty))
        .map(|(at, _)| text[..at].trim_end())
}

fn search(text: &str) -> Option<&str> {
    let rest = after_any(text, &["search", "look up", "find", "google"])?;
    let rest = after_any(rest, &["the web", "the internet", "web", "online"]).unwrap_or(rest);
    Some(after_any(rest, &["for", "about"]).unwrap_or(rest))
}

fn site(text: &str) -> Option<&str> {
    let site = after_any(text, &["go to", "open", "visit", "show"])?;
    let host = site.strip_prefix("https://").or_else(|| site.strip_prefix("http://")).unwrap_or(site);
    let host = host.split(['/', '?', '#']).next()?;
    let (name, ending) = host.rsplit_once('.')?;
    let plain = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '.'));
    (!site.contains(char::is_whitespace) && plain(name) && ending.len() >= 2 && ending.chars().all(char::is_alphabetic))
        .then_some(site)
}

pub(super) fn parse(text: &str) -> Option<Ask<'_>> {
    let mut text = text.trim().trim_end_matches(['.', '!', '?', ' ']);
    if text.len() > 500 || text.contains('\n') {
        return None;
    }
    while let Some(rest) = after_any(text, &["hey", "ok", "okay", "ferron ai", "can you", "could you", "would you", "please"]) {
        text = rest;
    }
    // "Open the browser and search for cats", "in the browser search for cats".
    let opened = after_any(text, &["open", "launch", "start"]).and_then(browser);
    if let Some(rest) = opened.or_else(|| after_any(text, &["in", "on", "use"]).and_then(browser)) {
        let rest = after_any(rest, &["and then", "and", "then", "to"]).unwrap_or(rest);
        if rest.is_empty() {
            return opened.map(|_| Ask::Open);
        }
        return search(rest).map(Ask::Search).or_else(|| site(rest).map(Ask::Site));
    }
    // "Search in the browser for cats".
    if let Some(rest) = after(text, "search").and_then(|s| after_any(s, &["in", "on"])).and_then(browser) {
        return Some(Ask::Search(after_any(rest, &["for", "about"]).unwrap_or(rest)));
    }
    let text = before_browser(text)?;
    search(text).map(Ask::Search).or_else(|| site(text).map(Ask::Site))
}

/// More words will follow, so a pause must not send the text.
pub(super) fn unfinished(text: &str) -> bool {
    match parse(text) {
        Some(Ask::Open) => ["and", "then", "to"].iter().any(|w| text.trim_end().to_ascii_lowercase().ends_with(&format!(" {w}"))),
        Some(_) => true,
        None => false,
    }
}

impl Chat {
    /// `None` if this is not about the browser, or Ferron Browser is not installed.
    pub(super) fn web(&mut self, d: &mut impl Desktop, text: &str, before: &memory::Topic) -> Option<Result<String>> {
        let ask = match parse(text) {
            Some(ask) => ask,
            // "Search for cats" right after the browser was opened.
            None if *before == memory::Topic::Browser => Ask::Search(crate::search::query(text)?),
            None => return None,
        };
        let address = match ask {
            Ask::Search("") => {
                self.topic = memory::Topic::Browser;
                return Some(Ok("What should I search for? Say “search” and the words.".into()));
            }
            Ask::Search(words) => Some(search_page(words)),
            Ask::Site(site) if site.contains("://") => Some(site.to_owned()),
            Ask::Site(site) => Some(format!("https://{site}")),
            Ask::Open => None,
        };
        let reply = match ask {
            Ask::Search(words) => format!("Searching for “{words}” in Ferron Browser."),
            Ask::Site(site) => format!("Opening {site} in Ferron Browser."),
            Ask::Open => "Opening Ferron Browser.".into(),
        };
        match self.browser(d, address.as_deref()) {
            Ok(false) => None,
            Ok(true) => Some(Ok(reply)),
            Err(error) => Some(Err(error)),
        }
    }

    /// Shows an address in Ferron Browser. `false` if it is not installed.
    pub(super) fn browser(&mut self, d: &mut impl Desktop, address: Option<&str>) -> Result<bool> {
        // It may have been started while the sentence was still coming.
        let starting = self.started.iter().any(|s| s.key == BROWSER);
        if !d.browser(address, starting)? {
            return Ok(false);
        }
        self.started.clear();
        self.recent = None;
        self.last = None;
        // Programs can't bring their own window to the front. The page is open even if this fails.
        let windows = d.windows().unwrap_or_default();
        if let Some(window) = windows.into_iter().find(|w| w.app_id.as_deref() == Some("ferron-browser")) {
            if !window.focused {
                let _ = harness::execute(d, Action::Focus { id: window.id }, EXECUTE);
            }
            self.last = Some(window.id);
        }
        self.topic = memory::Topic::Browser;
        Ok(true)
    }
}

pub(super) fn search_page(words: &str) -> String {
    reqwest::Url::parse_with_params(SEARCH, [("q", words)]).map(String::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_browser_requests() {
        for text in [
            "open this browser and search for Rust & C",
            "Open the browser, and search Rust & C.",
            "open ferron browser search Rust & C",
            "can you please open Ferron Browser and then look up Rust & C?",
            "search for Rust & C in the browser",
            "search Rust & C on ferron browser",
            "search in the browser for Rust & C",
            "use the browser to search the web for Rust & C",
        ] {
            assert_eq!(parse(text), Some(Ask::Search("Rust & C")), "{text}");
        }
        for text in ["open the browser and go to github.com/rust-lang", "open github.com/rust-lang in the browser"] {
            assert_eq!(parse(text), Some(Ask::Site("github.com/rust-lang")), "{text}");
        }
        for text in ["open browser", "open my browser.", "launch the web browser"] {
            assert_eq!(parse(text), Some(Ask::Open), "{text}");
        }
        for text in [
            "search for cats", "search for the best browser", "open brave browser and search cats", "open the browser and open vscode",
            "don't open the browser", "how do i search in the browser", "open it in the browser", "open browser settings",
            "open file:///etc/passwd in the browser", "search for ünïcode", "öpen", "",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
    }

    #[test]
    fn waits_for_the_words() {
        for text in ["open the browser and", "open the browser and search", "open the browser and search for ca"] {
            assert!(unfinished(text), "{text}");
        }
        assert!(!unfinished("open the browser") && !unfinished("open vscode"));
        assert_eq!(search_page("a&b c"), "https://html.duckduckgo.com/html/?q=a%26b+c");
    }
}
