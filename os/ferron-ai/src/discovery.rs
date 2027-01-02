//! Finds Settings pages and project folders on this computer. Nothing here is a fixed list,
//! so new ones are understood without an update of Ferron AI.
use crate::Result;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime},
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SettingsPage {
    pub name: String,
    pub flag: String,
    /// Other exact names of the page.
    #[serde(default)]
    pub names: Vec<String>,
    /// What can be found on it. Several pages can share one.
    #[serde(default)]
    pub keywords: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Project {
    pub name: String,
    pub path: PathBuf,
    /// An editor opened it before. Those come first, the newest one at the top.
    pub recent: bool,
}

pub(crate) fn settings_pages() -> Result<Vec<SettingsPage>> {
    let outdated = || "Ferron Settings did not list its pages. Please update it.".to_string();
    let mut child = Command::new("ferron-settings")
        .arg("--list-pages")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Couldn't start Ferron Settings: {e}"))?;
    // An older Settings opens its window instead of answering.
    let start = Instant::now();
    while child.try_wait().map_err(|e| e.to_string())?.is_none() {
        if start.elapsed() > Duration::from_secs(2) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(outdated());
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_string(&mut text).map_err(|e| e.to_string())?;
    }
    let mut pages: Vec<SettingsPage> = serde_json::from_str(&text).map_err(|_| outdated())?;
    pages.retain(|p| is_flag(&p.flag));
    Ok(pages)
}

pub(crate) fn is_flag(flag: &str) -> bool {
    flag.strip_prefix("--")
        .is_some_and(|f| !f.is_empty() && f.chars().all(|c| c.is_ascii_lowercase() || c == '-'))
}

pub(crate) fn projects() -> Vec<Project> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let config =
        std::env::var_os("XDG_CONFIG_HOME").map_or_else(|| home.join(".config"), PathBuf::from);
    find_projects(&home, &config)
}

fn find_projects(home: &Path, config: &Path) -> Vec<Project> {
    let mut recent: Vec<(SystemTime, PathBuf)> = Vec::new();
    for editor in ["Code", "VSCodium", "Code - OSS", "Cursor"] {
        let Ok(all) = fs::read_dir(config.join(editor).join("User/workspaceStorage")) else {
            continue;
        };
        for entry in all.flatten().map(|e| e.path()) {
            let folder = fs::read(entry.join("workspace.json"))
                .ok()
                .and_then(|raw| serde_json::from_slice::<serde_json::Value>(&raw).ok())
                .and_then(|v| v["folder"].as_str()?.strip_prefix("file://").map(decode));
            let used = fs::metadata(entry.join("state.vscdb"))
                .or_else(|_| fs::metadata(&entry))
                .and_then(|m| m.modified());
            if let (Some(folder), Ok(used)) = (folder, used)
                && folder.is_absolute()
                && folder.is_dir()
                && folder != home
            {
                recent.push((used, folder));
            }
        }
    }
    recent.sort_by(|a, b| b.cmp(a));
    let mut found: Vec<Project> = Vec::new();
    for path in recent.into_iter().map(|(_, path)| path) {
        add(&mut found, path, true);
    }
    // Projects can also sit in a folder such as ~/Projects or ~/work/clients.
    let mut left = 2000;
    let mut next = vec![home.to_owned()];
    for _ in 0..3 {
        let mut deeper = Vec::new();
        for folder in next {
            let Ok(all) = fs::read_dir(folder) else {
                continue;
            };
            for entry in all.flatten() {
                let hidden = entry.file_name().to_string_lossy().starts_with('.');
                // Links are left out, they could lead anywhere.
                if hidden || !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                if left == 0 {
                    return found;
                }
                left -= 1;
                let path = entry.path();
                let marks = [
                    ".git",
                    ".vscode",
                    "Cargo.toml",
                    "package.json",
                    "pyproject.toml",
                    "go.mod",
                ];
                if marks.iter().any(|m| path.join(m).exists()) {
                    add(&mut found, path, false);
                } else {
                    deeper.push(path);
                }
            }
        }
        deeper.sort();
        next = deeper;
    }
    found
}

fn add(found: &mut Vec<Project>, path: PathBuf, recent: bool) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    if let Some(name) = name.filter(|_| !found.iter().any(|p| p.path == path)) {
        found.push(Project { name, path, recent });
    }
}

fn key(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect()
}

pub(crate) fn folders(name: &str, inside: Option<&Path>) -> Vec<PathBuf> {
    if let Some(inside) = inside {
        return find_folders(inside, name);
    }
    match std::env::var_os("HOME") {
        Some(home) => find_folders(Path::new(&home), name),
        None => Vec::new(),
    }
}

/// A path is explicit. A spoken basename must be checked at every depth.
fn find_folders(home: &Path, name: &str) -> Vec<PathBuf> {
    if name.contains('/') || matches!(name, "." | "..") {
        let path = home.join(name.strip_prefix("~/").unwrap_or(name));
        return path.is_dir().then_some(path).into_iter().collect();
    }
    let wanted = key(name);
    if wanted.is_empty() {
        return Vec::new();
    }
    let words: Vec<_> = name
        .split(|c: char| !c.is_alphanumeric())
        .map(key)
        .filter(|w| !w.is_empty())
        .collect();
    let mut exact = Vec::new();
    let mut qualified = Vec::new();
    let mut similar = Vec::new();
    let mut stack = vec![(home.to_owned(), String::new())];
    while let Some((folder, parent)) = stack.pop() {
        let Ok(entries) = fs::read_dir(folder) else {
            continue;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                continue;
            }
            let file = entry.file_name();
            let file = file.to_string_lossy();
            if file.starts_with('.') {
                continue;
            }
            let own = key(&file);
            if own == wanted {
                exact.push(entry.path());
            } else if !parent.is_empty()
                && !own.is_empty()
                && wanted.strip_prefix(&parent) == Some(&own)
            {
                qualified.push(entry.path());
            } else if exact.is_empty()
                && qualified.is_empty()
                && words.iter().all(|w| own.contains(w))
            {
                similar.push(entry.path());
            }
            if !matches!(&*file, "node_modules" | "target" | "__pycache__") {
                stack.push((entry.path(), own));
            }
        }
    }
    let mut found = if !exact.is_empty() {
        exact
    } else if !qualified.is_empty() {
        qualified
    } else {
        similar
    };
    found.sort();
    found
}

/// Editors store folders as file addresses, where a space is "%20".
fn decode(text: &str) -> PathBuf {
    use std::os::unix::ffi::OsStringExt;
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        let code = bytes
            .get(i + 1..i + 3)
            .filter(|_| bytes[i] == b'%')
            .and_then(|h| std::str::from_utf8(h).ok())
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(bytes[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    std::ffi::OsString::from_vec(out).into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_recent_and_nested_projects() {
        let home = std::env::temp_dir().join(format!("ferron-projects-{}", std::process::id()));
        let config = home.join(".config");
        for folder in [
            "work/My App/.git",
            "site/.git",
            "site/inner/.git",
            "Music",
            ".cache/x/.git",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        for (id, folder) in [("a", "work/My%20App"), ("b", "gone")] {
            let store = config.join("Code/User/workspaceStorage").join(id);
            fs::create_dir_all(&store).unwrap();
            let json = format!(r#"{{"folder":"file://{}/{folder}"}}"#, home.display());
            fs::write(store.join("workspace.json"), json).unwrap();
        }
        let found = find_projects(&home, &config);
        let names: Vec<_> = found.iter().map(|p| (p.name.as_str(), p.recent)).collect();
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(names, [("My App", true), ("site", false)]);
    }

    #[test]
    fn finds_folders_by_spoken_names() {
        let home = std::env::temp_dir().join(format!("ferron-folders-{}", std::process::id()));
        for folder in [
            "Desktop/jsip/JSIP-mobile",
            "Desktop/jsip/JSIP-web",
            "Desktop/jsipHardware",
            "work/old/jsip",
            "a/notes",
            "b/notes",
            ".x/secret",
        ] {
            fs::create_dir_all(home.join(folder)).unwrap();
        }
        let find = |name: &str| -> Vec<String> {
            find_folders(&home, name)
                .iter()
                .map(|p| p.strip_prefix(&home).unwrap().display().to_string())
                .collect()
        };
        let results = [
            find("jsip"),
            find("JSIP mobile"),
            find("desktop jsip"),
            find("~/Desktop/jsip"),
            find("hardware"),
            find("notes"),
            find("b notes"),
            find("secret"),
        ];
        fs::remove_dir_all(&home).unwrap();
        assert_eq!(results[0], ["Desktop/jsip", "work/old/jsip"]);
        assert_eq!(results[1], ["Desktop/jsip/JSIP-mobile"]);
        assert_eq!(results[2], ["Desktop/jsip"]);
        assert_eq!(results[3], ["Desktop/jsip"]);
        assert_eq!(results[4], ["Desktop/jsipHardware"]);
        assert_eq!(results[5], ["a/notes", "b/notes"]);
        assert_eq!(results[6], ["b/notes"]);
        assert!(results[7].is_empty());
    }

    #[test]
    fn only_plain_flags_are_accepted() {
        assert!(is_flag("--desktop-dock"));
        for flag in ["--", "wifi", "--a b", "--a=b", "-x", "--X"] {
            assert!(!is_flag(flag), "{flag}");
        }
    }
}
