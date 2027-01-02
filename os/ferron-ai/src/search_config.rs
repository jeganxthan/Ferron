//! Which web search Ferron AI uses. Shared between Ferron Settings and the assistant.
#![allow(dead_code)] // Each side uses part of it.
use serde::{Deserialize, Serialize};
use std::{fs, io, path::PathBuf};

pub struct Service {
    pub id: &'static str,
    pub name: &'static str,
    /// The key in Passwords is saved for this address. Empty if none is needed.
    pub endpoint: &'static str,
    pub site: &'static str,
}

/// The first one is the default.
pub const SERVICES: [Service; 3] = [
    Service {
        id: "free",
        name: "Bing and Wikipedia, without a key",
        endpoint: "",
        site: "",
    },
    Service {
        id: "tavily",
        name: "Tavily",
        endpoint: "https://api.tavily.com/search",
        site: "tavily.com",
    },
    Service {
        id: "brave",
        name: "Brave Search",
        endpoint: "https://api.search.brave.com/res/v1/web/search",
        site: "brave.com/search/api",
    },
];

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Search {
    pub service: String,
}

fn path() -> io::Result<PathBuf> {
    Ok(crate::config::path()?.with_file_name("ai-search.json"))
}

pub fn read() -> Search {
    path()
        .and_then(fs::read)
        .ok()
        .and_then(|raw| serde_json::from_slice(&raw).ok())
        .unwrap_or_default()
}

pub fn save(search: &Search) -> io::Result<()> {
    let path = path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let new = path.with_extension("json.new");
    fs::write(&new, serde_json::to_vec_pretty(search)?)?;
    fs::rename(new, path)
}

impl Search {
    pub fn service(&self) -> &'static Service {
        SERVICES
            .iter()
            .find(|s| s.id == self.service)
            .unwrap_or(&SERVICES[0])
    }
}
