//! What the last request was about, so "3", "next" or "no, I mean the language" make sense.
use super::{live, preview};

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) enum Topic {
    #[default]
    None,
    /// The words of the last web search.
    Search(String),
    /// A question for the reasoning model.
    Talk,
    /// A command with a number. "{}" stands for the number.
    Number { command: String, n: usize },
}

impl Topic {
    pub fn number(command: impl Into<String>, n: impl Into<usize>) -> Self {
        Self::Number {
            command: command.into(),
            n: n.into(),
        }
    }

    /// "3" after "go to workspace 2" is "go to workspace 3".
    pub fn repeat(&self, text: &str) -> Option<String> {
        let Self::Number { command, n } = self else {
            return None;
        };
        let lower = text.to_lowercase();
        let words: Vec<String> = lower
            .split_whitespace()
            .map(|w| w.trim_matches([',', '.', '!', '?']))
            .filter(|w| {
                !matches!(
                    *w,
                    "" | "no"
                        | "not"
                        | "and"
                        | "now"
                        | "then"
                        | "go"
                        | "to"
                        | "i"
                        | "mean"
                        | "meant"
                        | "sorry"
                        | "number"
                        | "the"
                        | "one"
                        | "ok"
                        | "okay"
                        | "please"
                        | "also"
                )
            })
            .map(str::to_owned)
            .collect();
        let [word] = words.as_slice() else {
            // "One" is also the number, when nothing else was said.
            return (lower.trim().trim_end_matches('.') == "one")
                .then(|| command.replace("{}", "1"));
        };
        let number = match word.as_str() {
            "next" => n + 1,
            "previous" | "back" => n.checked_sub(1).filter(|n| *n > 0)?,
            "for" | "too" => return None,
            word => usize::from(live::tab(&["tab".into(), word.into()])?),
        };
        Some(command.replace("{}", &number.to_string()))
    }
}

#[derive(Debug, PartialEq)]
pub(super) enum Correction {
    Search(String),
    /// The user says it is wrong, but not what is right.
    Unclear,
}

/// Reads "no, I mean blood programming language" after a search for `last`.
pub(super) fn correction(text: &str, last: &str) -> Option<Correction> {
    let lower = text.to_lowercase().replace('’', "'");
    // A comma stays as a word of its own, it can separate the wrong from the right.
    let spaced = lower.replace([',', ';'], " , ");
    let words: Vec<&str> = spaced
        .split_whitespace()
        .map(|w| {
            w.trim_matches(['"', '“', '”'])
                .trim_end_matches(['.', '!', '?'])
        })
        .filter(|w| !w.is_empty())
        .collect();
    let starts = |list: &[&str]| {
        list.iter().any(|p| {
            let p: Vec<_> = p.split(' ').collect();
            words.starts_with(&p)
        })
    };
    if !starts(&[
        "no",
        "nope",
        "nah",
        "not",
        "wrong",
        "sorry",
        "incorrect",
        "actually",
        "but i",
        "i mean",
        "i meant",
        "i said",
        "i need",
        "i want",
        "i wanted",
        "i asked",
        "i am talking",
        "i'm talking",
        "i was talking",
        "i am asking",
        "i'm asking",
        "i am looking",
        "i'm looking",
        "that's not",
        "that is not",
        "thats not",
        "that's wrong",
        "it's not",
        "you are talking",
        "you're talking",
        "you are wrong",
    ]) {
        return None;
    }
    // The words after the last "I need", "I mean" and so on.
    let markers: [&[&str]; 17] = [
        &["search", "the", "web", "for"],
        &["search", "for"],
        &["search"],
        &["looking", "for"],
        &["asking", "about"],
        &["asking", "for"],
        &["asked", "for"],
        &["asked", "about"],
        &["talking", "about"],
        &["i", "need"],
        &["i", "want"],
        &["i", "wanted"],
        &["i", "mean"],
        &["i", "meant"],
        &["i", "said"],
        &["it's"],
        &["its"],
    ];
    let marked = (0..words.len()).rev().find_map(|i| {
        let marker = markers.iter().find(|m| words[i..].starts_with(m))?;
        // "You are talking about blood" is what went wrong.
        let theirs = i > 0
            && matches!(words[i - 1], "you" | "are" | "you're" | "your" | "ur")
            && words[..i]
                .iter()
                .rev()
                .take(2)
                .any(|w| w.starts_with("you") || *w == "ur");
        let negated = words.get(i + marker.len()).is_some_and(|w| *w == "not");
        (!theirs && !negated).then_some(i + marker.len())
    });
    let mut wrong: Vec<&str> = Vec::new();
    let mut tail: Vec<&str> = match marked {
        Some(i) => words[i..].to_vec(),
        None => {
            let skip = words
                .iter()
                .take_while(|w| {
                    matches!(
                        **w,
                        "no" | "nope"
                            | "nah"
                            | "wrong"
                            | "sorry"
                            | "incorrect"
                            | "actually"
                            | "that's"
                            | "that"
                            | "thats"
                            | "is"
                            | "it's"
                            | ","
                            | "but"
                    )
                })
                .count();
            let rest = &words[skip..];
            if rest.first().is_some_and(|w| w.starts_with("you")) {
                return Some(Correction::Unclear);
            }
            if rest.first() == Some(&"not") {
                let rest = &rest[1..];
                // "Not blood, blood language" or "not blood blood language".
                let cut = rest
                    .iter()
                    .position(|w| matches!(*w, "," | "but"))
                    .map(|i| i + 1)
                    .or_else(|| (1..rest.len()).find(|i| rest[*i] == rest[0]));
                match cut {
                    Some(cut) => rest[cut..].to_vec(),
                    None => return Some(Correction::Unclear),
                }
            } else {
                rest.to_vec()
            }
        }
    };
    if let Some(i) = tail
        .iter()
        .position(|w| matches!(*w, "not" | "instead" | "rather"))
    {
        wrong = tail.split_off(i);
    }
    let mut refers = false;
    while let Some(w) = tail.first() {
        match *w {
            "the" => refers = true,
            "," | "to" | "a" | "an" | "about" | "for" | "you" | "know" | "find" | "search"
            | "is" | "it's" => {}
            _ => break,
        }
        tail.remove(0);
    }
    while tail
        .last()
        .is_some_and(|w| matches!(*w, "please" | "sir" | "," | "and" | "one" | "but"))
    {
        tail.pop();
    }
    tail.retain(|w| *w != ",");
    let Some(first) = tail.first() else {
        return Some(Correction::Unclear);
    };
    // Something else: a thank you, a question, a command or a wish about the answer.
    if matches!(
        *first,
        "thanks"
            | "thank"
            | "problem"
            | "worries"
            | "nothing"
            | "ok"
            | "okay"
            | "stop"
            | "cancel"
            | "help"
            | "what"
            | "why"
            | "how"
            | "who"
            | "when"
            | "where"
            | "which"
            | "more"
            | "less"
            | "another"
            | "short"
            | "shorter"
            | "longer"
            | "simple"
            | "simpler"
            | "details"
            | "that"
            | "this"
            | "it"
            | "them"
    ) || preview::looks_like_command(first)
    {
        return None;
    }
    // "I need the programming language" still belongs to the search before.
    let mut query: Vec<&str> = Vec::new();
    if refers {
        query.extend(last.split_whitespace().filter(|w| {
            let same = |o: &&str| o.eq_ignore_ascii_case(w);
            !tail.iter().any(same) && !(wrong.len() > 2 && wrong.iter().any(same))
        }));
    }
    query.extend(tail);
    let query = query.join(" ");
    (query.len() <= 512).then_some(Correction::Search(query))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_number_repeats_the_last_command() {
        let topic = Topic::number("go to workspace {}", 2usize);
        for (text, n) in [
            ("3", "3"),
            ("no, 3", "3"),
            ("and now the third one.", "3"),
            ("next", "3"),
            ("previous", "1"),
            ("one", "1"),
        ] {
            assert_eq!(
                topic.repeat(text),
                Some(format!("go to workspace {n}")),
                "{text}"
            );
        }
        for text in ["", "no", "open 3", "3 4", "three apples", "to"] {
            assert_eq!(topic.repeat(text), None, "{text}");
        }
        assert_eq!(Topic::Talk.repeat("3"), None);
    }

    #[test]
    fn reads_what_was_meant() {
        for (text, query) in [
            (
                "no you are talking about blood i need blood programming language",
                "blood programming language",
            ),
            (
                "not blood blood programming language",
                "blood programming language",
            ),
            (
                "No, not blood, blood programming language.",
                "blood programming language",
            ),
            (
                "i mean the programming language",
                "blood programming language",
            ),
            (
                "no, blood programming language",
                "blood programming language",
            ),
            (
                "I want blood programming language not the blood",
                "blood programming language",
            ),
            ("no search for C++ tutorials please", "c++ tutorials"),
            ("that's not it, i was looking for rust", "rust"),
        ] {
            assert_eq!(
                correction(text, "blood language"),
                Some(Correction::Search(query.into())),
                "{text}"
            );
        }
        for text in [
            "no",
            "that's wrong",
            "you are talking about blood",
            "no not blood",
        ] {
            assert_eq!(
                correction(text, "blood language"),
                Some(Correction::Unclear),
                "{text}"
            );
        }
        for text in [
            "no thanks",
            "i want to open firefox",
            "who made it?",
            "i need more details",
            "open firefox",
            "nothing",
        ] {
            assert_eq!(correction(text, "blood language"), None, "{text}");
        }
    }
}
