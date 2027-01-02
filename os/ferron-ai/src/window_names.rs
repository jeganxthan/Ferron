use super::{Target, live, matches_app};
use ferron_ai::{App, Result};
use std::collections::HashSet;

fn app_for<'a>(w: &Target, apps: &'a [App]) -> Option<&'a App> {
    let id = w.app_id.as_deref()?;
    apps.iter()
        .find(|app| matches_app(&app.id, w))
        .or_else(|| {
            apps.iter().find(|app| {
                app.startup_wm_class
                    .as_deref()
                    .is_some_and(|c| c.eq_ignore_ascii_case(id))
            })
        })
        .or_else(|| live::find(apps, &[id.to_string()]))
}
pub fn label(w: &Target, apps: &[App]) -> String {
    let app = app_for(w, apps)
        .map(|a| a.name.as_str())
        .or(w.app_id.as_deref())
        .unwrap_or("Window");
    match w
        .title
        .as_deref()
        .map(str::trim)
        .filter(|t| !t.is_empty() && !t.eq_ignore_ascii_case(app))
    {
        Some(t) => format!(
            "{app} — {}",
            t.split_whitespace().collect::<Vec<_>>().join(" ")
        ),
        None => app.to_owned(),
    }
}

pub fn inventory(cmd: &str) -> bool {
    let words: Vec<_> = cmd.split_whitespace().collect();
    let count = cmd.starts_with("how many ")
        || cmd.starts_with("count ")
        || cmd.starts_with("tell me how many ");
    let list = cmd.starts_with("list ")
        || cmd.starts_with("show ")
        || cmd.starts_with("which ")
        || cmd.starts_with("what ");
    (count || list)
        && words
            .iter()
            .any(|w| matches!(*w, "apps" | "applications" | "windows" | "programs"))
        && (count
            || words
                .iter()
                .any(|w| matches!(*w, "open" | "opened" | "running")))
        && words.iter().all(|w| {
            matches!(
                *w,
                "how"
                    | "many"
                    | "count"
                    | "tell"
                    | "me"
                    | "list"
                    | "show"
                    | "which"
                    | "what"
                    | "apps"
                    | "applications"
                    | "windows"
                    | "programs"
                    | "are"
                    | "is"
                    | "open"
                    | "opened"
                    | "running"
                    | "currently"
                    | "right"
                    | "now"
                    | "i"
                    | "have"
                    | "do"
                    | "all"
                    | "the"
                    | "my"
                    | "there"
                    | "please"
            )
        })
}
pub fn summary(ws: &[Target], apps: &[App], list: bool) -> String {
    let n = ws
        .iter()
        .map(|w| {
            app_for(w, apps)
                .map(|a| a.id.to_lowercase())
                .or_else(|| w.app_id.as_ref().map(|s| s.to_lowercase()))
                .unwrap_or_else(|| format!("#{}", w.id))
        })
        .collect::<HashSet<_>>()
        .len();
    let mut result = format!(
        "{} {} open across {} {}.",
        n,
        if n == 1 { "app is" } else { "apps are" },
        ws.len(),
        if ws.len() == 1 { "window" } else { "windows" }
    );
    if list {
        for w in ws {
            result.push_str("\n• ");
            result.push_str(&label(w, apps));
            if w.minimized {
                result.push_str(" (minimized)")
            } else if w.focused {
                result.push_str(" (focused)")
            }
        }
    }
    result
}

pub fn focus_query(phrase: &str) -> Option<&str> {
    if let Some(name) = phrase
        .strip_prefix("open ")
        .filter(|s| s.starts_with("other ") || s.starts_with("the other "))
    {
        return Some(name);
    }
    [
        "switch to ",
        "switching to ",
        "switch back to ",
        "go to ",
        "focus on ",
        "focus ",
        "activate ",
        "bring up ",
        "bring me to ",
        "take me to ",
    ]
    .iter()
    .find_map(|p| phrase.strip_prefix(p))
    .or_else(|| {
        matches!(
            phrase,
            "other one"
                | "the other one"
                | "the other window"
                | "the other terminal"
                | "next terminal"
        )
        .then_some(phrase)
    })
}
pub fn choose(query: &str, ws: &[Target], apps: &[App], last: Option<u64>) -> Result<u64> {
    let query = query.strip_prefix("the ").unwrap_or(query);
    let cycle = ["other ", "next ", "another ", "previous "]
        .iter()
        .find_map(|p| query.strip_prefix(p));
    let name = cycle.unwrap_or(query);
    let ordinal = name.split_once(' ').and_then(|(n, rest)| {
        let index = match n {
            "first" | "1st" => 0,
            "second" | "2nd" => 1,
            "third" | "3rd" => 2,
            "fourth" | "4th" => 3,
            "fifth" | "5th" => 4,
            _ => return None,
        };
        Some((index, rest))
    });
    let name = ordinal.map_or(name, |(_, rest)| rest);
    let focused = ws.iter().find(|w| w.focused);
    let anchor = focused.or_else(|| ws.iter().find(|w| Some(w.id) == last));
    let sibling = cycle.is_some() && matches!(name, "one" | "window" | "one please");
    let name = name.strip_suffix(" window").unwrap_or(name);
    let app = live::find(apps, &[name.to_owned()]);
    let name = match name {
        "brave" => "brave-browser",
        "chrome" => "google-chrome",
        "vs code" | "visual studio code" => "vscode",
        _ => name,
    };
    let matches = |w: &&Target| {
        if sibling {
            return anchor.is_some_and(|a| a.app_id.is_some() && a.app_id == w.app_id);
        }
        if let Some(app) = app {
            return app_for(w, apps).is_some_and(|a| a.id == app.id) || matches_app(&app.id, w);
        }
        matches_app(name, w)
            || name.trim_start_matches('#').parse().ok() == Some(w.id)
            || w.title.as_deref().is_some_and(|t| t.to_lowercase() == name)
            || label(w, apps).to_lowercase() == name
    };
    let mut candidates: Vec<_> = ws.iter().filter(matches).collect();
    candidates.sort_by_key(|w| w.id);
    if let Some((i, _)) = ordinal {
        return candidates
            .get(i)
            .map(|w| w.id)
            .ok_or_else(|| "There aren't that many matching windows.".into());
    }
    if cycle.is_some() {
        if let Some(i) = candidates
            .iter()
            .position(|w| Some(w.id) == anchor.map(|a| a.id))
        {
            let n = candidates.len();
            if n < 2 {
                return Err("There isn't another matching window open.".into());
            }
            let step = if query.starts_with("previous ") {
                n - 1
            } else {
                1
            };
            return Ok(candidates[(i + step) % n].id);
        }
    }
    match candidates.as_slice() {
        [w] => Ok(w.id),
        [] => Err(
            "I couldn't find that window. Ask “What apps are open?” to see their titles.".into(),
        ),
        _ => Err(format!(
            "Which window? {}. You can say “focus the second {name}”.",
            candidates
                .iter()
                .enumerate()
                .map(|(i, w)| format!("{}. {}", i + 1, label(w, apps)))
                .collect::<Vec<_>>()
                .join(" or ")
        )),
    }
}
