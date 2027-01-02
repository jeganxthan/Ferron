//! "Open with": the applications registered for a file's type, through `gio`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Enough to choose from; the menu must fit the window.
const SHOWN: usize = 12;

pub struct Application {
    pub name: String,
    /// Its `.desktop` file.
    pub entry: PathBuf,
}

fn gio(args: &[&str], path: Option<&Path>) -> String {
    let mut command = Command::new("gio");
    command.args(args).args(path);
    command.output().map_or_else(
        |_| String::new(),
        |o| String::from_utf8_lossy(&o.stdout).into_owned(),
    )
}

/// Those that can open `path`, the default first.
pub fn for_file(path: &Path) -> Vec<Application> {
    let info = gio(&["info", "-a", "standard::content-type"], Some(path));
    let Some(kind) = info
        .lines()
        .find_map(|l| l.trim().strip_prefix("standard::content-type: "))
    else {
        return Vec::new();
    };
    let folders = data_folders();
    ids(&gio(&["mime", kind], None))
        .into_iter()
        .filter_map(|id| {
            let entry = folders
                .iter()
                .map(|f| f.join("applications").join(&id))
                .find(|p| p.is_file())?;
            let name = name(&fs::read_to_string(&entry).ok()?)?;
            Some(Application { name, entry })
        })
        .take(SHOWN)
        .collect()
}

/// Every desktop file named in `gio mime`'s report, once each, in order. The
/// headings around them are translated, so they are not relied on.
fn ids(report: &str) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for word in report
        .split_whitespace()
        .filter(|w| w.ends_with(".desktop"))
    {
        if !ids.iter().any(|i| i == word) {
            ids.push(word.to_owned());
        }
    }
    ids
}

fn data_folders() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    let shared =
        std::env::var_os("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    home.into_iter()
        .chain(std::env::split_paths(&shared))
        .collect()
}

/// The untranslated name, unless the entry says it is deleted.
fn name(entry: &str) -> Option<String> {
    let mut lines = entry
        .lines()
        .skip_while(|l| *l != "[Desktop Entry]")
        .skip(1);
    let (mut name, mut hidden) = (None, false);
    for line in lines.by_ref().take_while(|l| !l.starts_with('[')) {
        if let Some(value) = line.strip_prefix("Name=") {
            name = Some(value.to_owned());
        }
        hidden |= line == "Hidden=true";
    }
    name.filter(|_| !hidden)
}

pub fn launch(entry: &Path, file: &Path) {
    let child = Command::new("gio")
        .arg("launch")
        .arg(entry)
        .arg(file)
        .spawn();
    // Waited for on a thread, so none is left as a zombie.
    if let Ok(mut child) = child {
        std::thread::spawn(move || child.wait());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn applications_are_read_from_the_report_and_entries() {
        let report = "Default application for “text/plain”: a.desktop\nRegistered:\n\tb.desktop\n\ta.desktop\n";
        assert_eq!(ids(report), ["a.desktop", "b.desktop"]);
        let entry = "[Desktop Entry]\nName=Editor\nName[de]=E\n[Desktop Action x]\nName=Other\n";
        assert_eq!(name(entry).as_deref(), Some("Editor"));
        assert_eq!(name("[Desktop Entry]\nName=Gone\nHidden=true\n"), None);
    }
}
