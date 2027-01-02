//! Answers questions with installed plugins.
use crate::{
    plugin_catalog,
    plugin_host::{self, Reply},
};

/// Remembers the last question, so "summarize them" works after "how many emails did I get?".
#[derive(Default)]
pub struct Plugins {
    last: Option<String>,
}

impl Plugins {
    pub fn answer(&mut self, text: &str) -> Option<String> {
        if text.starts_with('/') {
            return None;
        }
        let text = match self.last.take() {
            Some(last) if follows(text) => format!("{text} {last}"),
            _ => text.to_owned(),
        };
        for plugin in plugin_catalog::installed()
            .into_iter()
            .filter(|p| p.responds(&text))
        {
            let reply = match plugin_host::request(&plugin, "query", &(), &text) {
                Ok(r) if r.skip => continue,
                Ok(r) => r,
                Err(e) => return Some(e.into()),
            };
            if !reply.error.is_empty() {
                return Some(reply.error);
            }
            self.last = Some(text.clone());
            if !reply.summarize {
                return Some(list(reply));
            }
            return Some(match crate::conversation::summarize(&text, &material(&reply)) {
                Ok(summary) => format!("{}\n\n{summary}", plain(&reply.message)),
                Err(error) => format!("{}\n\nI couldn’t summarize them. {error}", list(reply)),
            });
        }
        None
    }
}

/// Short requests that only make sense after an answer.
fn follows(text: &str) -> bool {
    let text = text.to_lowercase();
    let mut words = text.split_whitespace().map(|w| w.trim_matches([',', '.', '?', '!'])).peekable();
    let mut asked = false;
    words.peek().is_some()
        && words.all(|w| {
            asked |= w.starts_with("summar") || matches!(w, "read" | "list" | "show");
            w.starts_with("summar")
                || matches!(
                    w,
                    "read" | "list" | "show" | "them" | "it" | "those" | "these" | "all" | "me" | "please" | "can"
                        | "you" | "a" | "give" | "of" | "and" | "now" | "short" | "the" | "to"
                )
        })
        && asked
}

fn plain(text: &str) -> String {
    text.replace('`', "’").replace('*', "∗")
}

fn list(reply: Reply) -> String {
    let mut out = plain(&reply.message);
    for item in reply.items {
        out.push_str(&format!("\n- **{}** — {}", plain(&item.title), plain(&item.detail)));
    }
    out
}

fn material(reply: &Reply) -> String {
    let mut out = reply.message.clone();
    for (i, item) in reply.items.iter().enumerate() {
        out.push_str(&format!("\n\n[{}] {} | {}\n{}", i + 1, item.title, item.detail, item.text));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follow_ups_need_an_earlier_question() {
        for text in ["summarize them", "Can you summarise it?", "give me a summary", "show them"] {
            assert!(follows(text), "{text}");
        }
        for text in ["", "show windows", "summarize this page", "them", "can you", "read https://example.org"] {
            assert!(!follows(text), "{text}");
        }
    }

    #[test]
    fn replies_become_markdown() {
        let reply: Reply = serde_json::from_str(
            r#"{"message":"You have 1 email.","items":[{"title":"A*b","detail":"Hi"}]}"#,
        ).unwrap();
        assert!(!reply.summarize);
        assert_eq!(material(&reply), "You have 1 email.\n\n[1] A*b | Hi\n");
        assert_eq!(list(reply), "You have 1 email.\n- **A∗b** — Hi");
    }
}
