//! How Ferron AI talks. Shared between Ferron Settings and the assistant.
#![allow(dead_code)] // Each side uses part of it.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

pub struct Style {
    pub id: &'static str,
    pub name: &'static str,
    pub prompt: &'static str,
}

pub const CUSTOM: &str = "custom";
pub const CUSTOM_LIMIT: usize = 2000;
pub const NAME_LIMIT: usize = 40;

/// The first one is the default.
pub const STYLES: [Style; 4] = [
    Style {
        id: "assistant",
        name: "Personal assistant",
        prompt: "You are a courteous personal assistant. Be calm, polite and attentive. Answer first, then add only what helps. When you got something wrong, apologize briefly and correct it.",
    },
    Style {
        id: "friendly",
        name: "Friendly",
        prompt: "You are a warm, cheerful friend. Use everyday words and a relaxed tone. Keep answers short and encouraging, without exaggerating.",
    },
    Style {
        id: "professional",
        name: "Professional",
        prompt: "You are a precise expert. Be direct and factual. Lead with the answer, skip small talk, and say clearly when something is uncertain.",
    },
    Style {
        id: "teacher",
        name: "Teacher",
        prompt: "You are a patient teacher. Explain step by step in simple words, give one small example, and define every technical term you need.",
    },
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Persona {
    /// What the user wants to be called. Empty for no name.
    pub name: String,
    pub style: String,
    pub custom: String,
}

impl Default for Persona {
    fn default() -> Self {
        Self {
            name: "sir".into(),
            style: STYLES[0].id.into(),
            custom: String::new(),
        }
    }
}

fn path() -> io::Result<PathBuf> {
    Ok(crate::config::path()?.with_file_name("ai-persona.json"))
}

pub fn read() -> Persona {
    path()
        .and_then(fs::read)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save(persona: &Persona) -> io::Result<()> {
    use std::{io::Write, os::unix::fs::OpenOptionsExt};
    let path = path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let new = path.with_extension("json.new");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(&serde_json::to_vec_pretty(persona)?)?;
    file.sync_all()?;
    fs::rename(new, path)
}

impl Persona {
    pub fn name(&self) -> String {
        let name: String = self
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(NAME_LIMIT)
            .collect();
        name.trim().into()
    }

    /// The chosen style, or the own text. An empty own text falls back to the default.
    pub fn prompt(&self) -> String {
        let own: String = self.custom.trim().chars().take(CUSTOM_LIMIT).collect();
        if self.style == CUSTOM && !own.is_empty() {
            return own;
        }
        STYLES
            .iter()
            .find(|s| s.id == self.style)
            .unwrap_or(&STYLES[0])
            .prompt
            .into()
    }

    pub fn system(&self) -> String {
        let name = self.name();
        let mut out = self.prompt();
        if !name.is_empty() {
            out.push_str(&format!(
                "\nAddress the user as “{name}”, naturally and at most once per answer."
            ));
        }
        out
    }
}

/// Adds the name to a short spoken-style reply: "Opening Firefox." becomes "Opening Firefox, sir."
pub fn address(reply: &str, name: &str) -> String {
    let named = reply.to_lowercase().contains(&name.to_lowercase());
    match reply.strip_suffix('.') {
        Some(start)
            if !name.is_empty()
                && !named
                && reply.len() <= 200
                && !reply.contains(['\n', '`'])
                && !reply.contains("://")
                && !start.ends_with('.') =>
        {
            format!("{start}, {name}.")
        }
        _ => reply.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompts_and_names() {
        let mut p = Persona::default();
        assert!(p.system().starts_with(STYLES[0].prompt) && p.system().contains("“sir”"));
        p.style = CUSTOM.into();
        assert_eq!(p.prompt(), STYLES[0].prompt);
        p.custom = " Talk like a pirate. ".into();
        p.name = "  ".into();
        assert_eq!(p.system(), "Talk like a pirate.");
        let old: Persona = serde_json::from_str(r#"{"name":"Sam"}"#).unwrap();
        assert_eq!(
            (old.name.as_str(), old.style.as_str()),
            ("Sam", "assistant")
        );
    }

    #[test]
    fn short_replies_use_the_name() {
        assert_eq!(
            address("Switched to workspace 3.", "sir"),
            "Switched to workspace 3, sir."
        );
        for same in [
            "Which app?",
            "Yes, sir.",
            "One.\nTwo.",
            "See https://a.org.",
            "Wait...",
        ] {
            assert_eq!(address(same, "sir"), same);
        }
        assert_eq!(address("Done.", ""), "Done.");
    }
}
