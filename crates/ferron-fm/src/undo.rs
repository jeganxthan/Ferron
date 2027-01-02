//! What can be taken back, and restoring from the Trash. Undoing never deletes
//! anything for good: what an operation added goes to the Trash.

use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicBool;

use crate::{clipboard, ops};

pub enum Step {
    /// Each item as (where it was, where it went): moves and renames.
    Moved(Vec<(PathBuf, PathBuf)>),
    /// Copies, pasted images and new folders.
    Added(Vec<PathBuf>),
    /// Where the trashed items were.
    Trashed(Vec<PathBuf>),
    /// Items brought back from the Trash.
    Restored(Vec<PathBuf>),
    /// Several, done in this order.
    Several(Vec<Step>),
}

/// Takes `step` back. Carries on past an item that fails, and reports the first.
pub fn run(step: Step, cancel: &AtomicBool) -> io::Result<()> {
    match step {
        Step::Moved(items) => first_error(
            items
                .into_iter()
                .rev()
                .map(|(was, now)| ops::move_to(&now, &was, cancel).map_err(|e| named(&was, &e))),
        ),
        // A folder just made and still empty need not go to the Trash.
        Step::Added(paths) => {
            let left: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| fs::remove_dir(p).is_err())
                .collect();
            if left.is_empty() {
                Ok(())
            } else {
                ops::trash(&left)
            }
        }
        Step::Restored(paths) => ops::trash(&paths),
        Step::Trashed(paths) => first_error(paths.iter().map(|p| restore_original(p))),
        Step::Several(steps) => first_error(steps.into_iter().rev().map(|s| run(s, cancel))),
    }
}

/// Runs all of them, returning the first failure.
fn first_error(results: impl Iterator<Item = io::Result<()>>) -> io::Result<()> {
    // Collected first, so that a failure does not stop the rest.
    results.collect::<Vec<_>>().into_iter().collect()
}

fn named(path: &Path, error: &io::Error) -> io::Error {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let text = if error.kind() == io::ErrorKind::AlreadyExists {
        "something else has that name now".to_owned()
    } else {
        error.to_string()
    };
    io::Error::other(format!("{name}: {text}"))
}

fn gio(args: &[&OsStr]) -> io::Result<Vec<u8>> {
    let output = Command::new("gio").args(args).output()?;
    if output.status.success() {
        return Ok(output.stdout);
    }
    Err(io::Error::other(
        String::from_utf8_lossy(&output.stderr).trim().to_owned(),
    ))
}

/// The newest trashed item that came from `original` goes back there.
fn restore_original(original: &Path) -> io::Result<()> {
    let list = gio(&["trash".as_ref(), "--list".as_ref()])?;
    let uris = list.split(|&b| b == b'\n').filter_map(|line| {
        let tab = line.iter().position(|&b| b == b'\t')?;
        (line[tab + 1..] == *original.as_os_str().as_bytes())
            .then(|| OsStr::from_bytes(&line[..tab]))
    });
    // Dates are written so that they sort as text.
    let newest = uris.max_by_key(|uri| {
        gio(&[
            "info".as_ref(),
            "-a".as_ref(),
            "trash::deletion-date".as_ref(),
            uri,
        ])
        .map(|out| {
            String::from_utf8_lossy(&out)
                .lines()
                .last()
                .unwrap_or_default()
                .trim()
                .to_owned()
        })
        .unwrap_or_default()
    });
    let uri = newest.ok_or_else(|| named(original, &io::Error::other("no longer in the Trash")))?;
    gio(&["trash".as_ref(), "--restore".as_ref(), uri]).map_err(|e| named(original, &e))?;
    Ok(())
}

/// Where the items of the home Trash are listed.
pub fn trash_folder(home: &Path) -> PathBuf {
    let data =
        std::env::var_os("XDG_DATA_HOME").map_or_else(|| home.join(".local/share"), PathBuf::from);
    data.join("Trash/files")
}

/// Puts items of the home Trash, given by their path inside it, back. Returns
/// where those that made it now are, and the first failure.
pub fn restore(items: &[PathBuf]) -> (Vec<PathBuf>, io::Result<()>) {
    let mut restored = Vec::new();
    let result = first_error(items.iter().map(|item| {
        let name = item
            .file_name()
            .ok_or_else(|| io::Error::other("Nothing to restore"))?;
        let mut info = name.to_owned();
        info.push(".trashinfo");
        let info = item
            .parent()
            .and_then(Path::parent)
            .map(|t| t.join("info").join(info));
        let original = info
            .and_then(|i| fs::read(i).ok())
            .and_then(|text| original_path(&text));
        // `gio` takes the name as it would appear in a URI.
        let uri = clipboard::list(&[PathBuf::from("/").join(name)]);
        let uri = uri.trim_end().replacen("file://", "trash://", 1);
        gio(&["trash".as_ref(), "--restore".as_ref(), uri.as_ref()])
            .map_err(|e| named(item, &e))?;
        restored.extend(original);
        Ok(())
    }));
    (restored, result)
}

fn original_path(info: &[u8]) -> Option<PathBuf> {
    let line = info
        .split(|&b| b == b'\n')
        .find_map(|l| l.strip_prefix(b"Path="))?;
    // A relative path belongs to another drive's Trash, not this one.
    line.starts_with(b"/")
        .then(|| PathBuf::from(clipboard::decode(line)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moves_and_new_folders_are_taken_back_in_reverse_order() {
        let d = std::env::temp_dir().join(format!("ferron-fm-undo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("new")).unwrap();
        fs::write(d.join("new/b"), "x").unwrap();
        let step = Step::Several(vec![
            Step::Added(vec![d.join("new")]),
            Step::Moved(vec![(d.join("a"), d.join("new/b"))]),
        ]);
        run(step, &AtomicBool::new(false)).unwrap();
        assert!(d.join("a").is_file() && !d.join("new").exists());

        // Never over something that has appeared since.
        fs::write(d.join("c"), "kept").unwrap();
        let back = Step::Moved(vec![(d.join("c"), d.join("a"))]);
        assert!(run(back, &AtomicBool::new(false)).is_err());
        assert_eq!(fs::read_to_string(d.join("c")).unwrap(), "kept");
        assert_eq!(
            original_path(b"[Trash Info]\nPath=/a%20b\n"),
            Some("/a b".into())
        );
        fs::remove_dir_all(&d).unwrap();
    }
}
