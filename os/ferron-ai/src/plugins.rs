//! Answers questions with installed plugins.
use crate::{
    harness,
    plugin_host::{self, Reply},
};

/// Remembers the last question, so "summarize them" works after "how many emails did I get?".
#[derive(Default)]
pub struct Plugins {
    last: Option<String>,
    /// What the items of the last answer were about.
    asks: Vec<String>,
}

impl Plugins {
    pub fn answer(&mut self, text: &str) -> Option<String> {
        if text.starts_with('/') {
            return None;
        }
        let asks = std::mem::take(&mut self.asks);
        let last = self.last.take();
        let text = match (pick(text, &asks), last) {
            (Some(Pick::One(ask)), _) => ask,
            (Some(Pick::Unclear), last) => {
                self.last = last;
                self.asks = asks;
                return Some("Which one? Say its number, for example “explain 1”.".into());
            }
            (None, Some(last)) if follows(text) => format!("{text} {last}"),
            _ => text.to_owned(),
        };
        for plugin in harness::plugins().into_iter().filter(|p| p.responds(&text)) {
            let reply = match plugin_host::request(&plugin, "query", &(), &text) {
                Ok(r) if r.skip => continue,
                Ok(r) => r,
                Err(e) => return Some(e.into()),
            };
            if !reply.error.is_empty() {
                return Some(reply.error);
            }
            self.last = Some(text.clone());
            self.asks = reply.items.iter().map(|i| i.ask.clone()).collect();
            if !reply.summarize {
                return Some(list(reply));
            }
            return Some(
                match crate::conversation::summarize(&text, &material(&reply)) {
                    Ok(summary) => format!("{}\n\n{summary}", plain(&reply.message)),
                    Err(error) => format!("{}\n\nI couldn’t summarize them. {error}", list(reply)),
                },
            );
        }
        None
    }
}

enum Pick {
    /// The question for the plugin.
    One(String),
    Unclear,
}

/// "Explain the second one" or "more details" after a list. Only the plugin sees the result.
fn pick(text: &str, asks: &[String]) -> Option<Pick> {
    if asks.iter().all(String::is_empty) {
        return None;
    }
    let text = text.to_lowercase();
    let (mut index, mut number, mut more, mut explain) = (None, None, false, false);
    for word in text
        .split_whitespace()
        .map(|w| w.trim_matches([',', '.', '?', '!']))
    {
        if let Some(i) = ["first", "second", "third", "fourth", "fifth"]
            .iter()
            .position(|w| *w == word)
        {
            index = Some(i);
        } else if word == "last" {
            index = Some(asks.len() - 1);
        } else if let Ok(n) = word.trim_start_matches('#').parse::<usize>() {
            number = Some((n, word.starts_with('#')));
        } else if word.starts_with("summar") || word == "explain" {
            explain = true;
        } else if matches!(word, "detail" | "details" | "more" | "deeper" | "info") {
            more = true;
        } else if !matches!(
            word,
            "play"
                | "the"
                | "one"
                | "about"
                | "me"
                | "tell"
                | "show"
                | "give"
                | "it"
                | "that"
                | "this"
                | "number"
                | "please"
                | "can"
                | "could"
                | "you"
                | "in"
                | "of"
                | "on"
                | "for"
                | "deep"
                | "a"
                | "and"
        ) {
            return None;
        }
    }
    // "1" is the place in the list. "#12", or a number beyond the list, is its own number.
    if let Some((n, own)) = number {
        let place = n.checked_sub(1).filter(|i| !own && *i < asks.len());
        let mut same = (0..asks.len()).filter(|i| asks[*i].ends_with(&format!("#{n}")));
        index = place.or_else(|| same.next());
        if place.is_none() && same.next().is_some() {
            return Some(Pick::Unclear);
        }
    } else if index.is_none() {
        if !more && !explain {
            return None;
        }
        if asks.len() > 1 {
            return Some(Pick::Unclear);
        }
        index = Some(0);
    }
    let ask = asks.get(index?).filter(|a| !a.is_empty())?;
    Some(Pick::One(format!(
        "{} {ask}",
        if explain { "explain" } else { "details of" }
    )))
}

/// Short requests that only make sense after an answer.
fn follows(text: &str) -> bool {
    let text = text.to_lowercase();
    let mut words = text
        .split_whitespace()
        .map(|w| w.trim_matches([',', '.', '?', '!']))
        .peekable();
    let mut asked = false;
    words.peek().is_some()
        && words.all(|w| {
            asked |= w.starts_with("summar") || matches!(w, "read" | "list" | "show" | "explain");
            w.starts_with("summar")
                || matches!(
                    w,
                    "read"
                        | "list"
                        | "show"
                        | "explain"
                        | "them"
                        | "it"
                        | "those"
                        | "these"
                        | "all"
                        | "me"
                        | "please"
                        | "can"
                        | "you"
                        | "a"
                        | "give"
                        | "of"
                        | "and"
                        | "now"
                        | "short"
                        | "the"
                        | "to"
                )
        })
        && asked
}

fn plain(text: &str) -> String {
    text.replace('`', "’").replace('*', "∗")
}

fn list(reply: Reply) -> String {
    let mut out = plain(&reply.message);
    // Numbers only where "explain 2" works.
    let numbered = reply.items.len() > 1 && reply.items.iter().any(|i| !i.ask.is_empty());
    for (i, item) in reply.items.into_iter().enumerate() {
        let mark = if numbered {
            format!("{}.", i + 1)
        } else {
            "-".into()
        };
        out.push_str(&format!(
            "\n{mark} **{}** — {}",
            plain(&item.title),
            plain(&item.detail)
        ));
    }
    out
}

fn material(reply: &Reply) -> String {
    let mut out = reply.message.clone();
    for (i, item) in reply.items.iter().enumerate() {
        out.push_str(&format!(
            "\n\n[{}] {} | {}\n{}",
            i + 1,
            item.title,
            item.detail,
            item.text
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_ups_need_an_earlier_question() {
        for text in [
            "summarize them",
            "Can you summarise it?",
            "give me a summary",
            "show them",
        ] {
            assert!(follows(text), "{text}");
        }
        assert!(follows("explain it"));
        for text in [
            "",
            "show windows",
            "summarize this page",
            "them",
            "can you",
            "read https://example.org",
        ] {
            assert!(!follows(text), "{text}");
        }
    }

    #[test]
    fn items_can_be_picked() {
        let asks: Vec<String> = ["issue a/b#40", "pull request a/b#12", ""]
            .map(Into::into)
            .to_vec();
        let one = |text: &str, asks: &[String]| match pick(text, asks) {
            Some(Pick::One(ask)) => ask,
            Some(Pick::Unclear) => "?".into(),
            None => String::new(),
        };
        for (text, expected) in [
            ("explain the second one", "explain pull request a/b#12"),
            (
                "Tell me more about the first one.",
                "details of issue a/b#40",
            ),
            ("2", "details of pull request a/b#12"),
            ("explain #12", "explain pull request a/b#12"),
            ("more details", "?"),
            ("explain it", "?"),
            ("summarize them", ""),
            ("the third one", ""),
            ("7", ""),
            ("0", ""),
            ("play the first one", "details of issue a/b#40"),
            ("play", ""),
            ("play it", ""),
            ("open the first one", ""),
            ("close 2", ""),
            ("it", ""),
            ("explain 2 pointers in rust", ""),
        ] {
            assert_eq!(one(text, &asks), expected, "{text}");
        }
        let asks: Vec<String> = ["issue a/b#5", "issue c/d#5", "issue a/b#1"]
            .map(Into::into)
            .to_vec();
        for (text, expected) in [
            ("1", "details of issue a/b#5"),
            ("#1", "details of issue a/b#1"),
            ("#5", "?"),
            ("explain 5", "?"),
        ] {
            assert_eq!(one(text, &asks), expected, "{text}");
        }
        assert_eq!(one("more details", &asks[2..]), "details of issue a/b#1");
        assert_eq!(one("explain it", &[]), "");
    }

    #[test]
    fn replies_become_markdown() {
        let reply: Reply = serde_json::from_str(
            r#"{"message":"You have 1 email.","items":[{"title":"A*b","detail":"Hi"}]}"#,
        )
        .unwrap();
        assert!(!reply.summarize);
        assert_eq!(material(&reply), "You have 1 email.\n\n[1] A*b | Hi\n");
        assert_eq!(list(reply), "You have 1 email.\n- **A∗b** — Hi");
    }
}
