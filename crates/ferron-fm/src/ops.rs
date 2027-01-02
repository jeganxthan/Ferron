//! Rename, trash, copy and move. Nothing here overwrites an existing file.

use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, FileTimes, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};

const CHUNK: usize = 1 << 20;

/// `rename(2)` that fails rather than replacing what is already at `to`.
fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    let c = |p: &Path| CString::new(p.as_os_str().as_bytes()).map_err(io::Error::other);
    let (old, new) = (c(from)?, c(to)?);
    // SAFETY: both are NUL-terminated and live across the call.
    let result = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // Some filesystems lack the flag: check first, then rename.
    if error.raw_os_error() == Some(libc::EINVAL) && !to.starts_with(from) {
        if to.symlink_metadata().is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        return fs::rename(from, to);
    }
    Err(error)
}

pub fn rename(from: &Path, new_name: &str) -> io::Result<PathBuf> {
    if matches!(new_name, "" | "." | "..") || new_name.contains(['/', '\0']) {
        return Err(io::Error::other("That name is not allowed"));
    }
    let to = from.with_file_name(new_name);
    if to != from {
        rename_noreplace(from, &to)?;
    }
    Ok(to)
}

/// `gio` implements the freedesktop trash, including the ones on other drives.
/// A failure is reported; the file is never deleted outright instead.
pub fn trash(paths: &[PathBuf]) -> io::Result<()> {
    let output = Command::new("gio").arg("trash").arg("--").args(paths).output()?;
    if output.status.success() {
        return Ok(());
    }
    Err(io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned()))
}

/// Adds up the files under `dir`, without following links or entering other
/// drives. The flag is false if something could not be read or it was cancelled.
pub fn folder_size(dir: &Path, cancel: &AtomicBool, progress: &mut dyn FnMut(u64)) -> (u64, bool) {
    let Ok(top) = dir.symlink_metadata() else { return (0, false) };
    let (mut total, mut complete) = (0, true);
    let mut folders = vec![dir.to_path_buf()];
    while let Some(folder) = folders.pop() {
        let Ok(items) = fs::read_dir(&folder) else {
            complete = false;
            continue;
        };
        for item in items {
            if cancel.load(Ordering::Relaxed) {
                return (total, false);
            }
            // Does not follow symlinks.
            match item.and_then(|i| Ok((i.metadata()?, i))) {
                Ok((meta, item)) if meta.is_dir() => {
                    if meta.dev() == top.dev() {
                        folders.push(item.path());
                    }
                }
                Ok((meta, _)) => total += meta.len(),
                Err(_) => complete = false,
            }
        }
        progress(total);
    }
    (total, complete)
}

/// `name`, then `name (2)`, `name (3)`, keeping a file's extension last.
fn numbered(name: &OsStr, n: u32, is_dir: bool) -> OsString {
    if n == 1 {
        return name.to_owned();
    }
    let path = Path::new(name);
    let (stem, ext) = match (is_dir, path.file_stem(), path.extension()) {
        (false, Some(stem), Some(ext)) => (stem, Some(ext)),
        _ => (name, None),
    };
    let mut out = stem.to_owned();
    out.push(format!(" ({n})"));
    if let Some(ext) = ext {
        out.push(".");
        out.push(ext);
    }
    out
}

/// Makes `New folder`, numbered if that is taken.
pub fn new_folder(dir: &Path) -> io::Result<PathBuf> {
    for n in 1.. {
        let path = dir.join(numbered(OsStr::new("New folder"), n, true));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

struct Job<'a> {
    cancel: &'a AtomicBool,
    copied: u64,
    progress: &'a mut dyn FnMut(u64),
}

impl Job<'_> {
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("Cancelled"));
        }
        Ok(())
    }
}

/// A destination that has been claimed but not yet filled.
enum Node {
    Link,
    Dir,
    File(File, File),
}

/// Fails with `AlreadyExists` rather than touching anything at `to`.
fn create(from: &Path, to: &Path, meta: &Metadata) -> io::Result<Node> {
    if meta.is_symlink() {
        symlink(fs::read_link(from)?, to)?;
        Ok(Node::Link)
    } else if meta.is_dir() {
        fs::create_dir(to)?;
        Ok(Node::Dir)
    } else if meta.is_file() {
        let source = File::open(from)?;
        let target = OpenOptions::new().write(true).create_new(true).mode(0o600).open(to)?;
        Ok(Node::File(source, target))
    } else {
        Err(io::Error::other(format!("{} is not a regular file", from.display())))
    }
}

fn fill(node: Node, from: &Path, to: &Path, meta: &Metadata, job: &mut Job) -> io::Result<()> {
    let target = match node {
        Node::Link => return Ok(()),
        Node::Dir => {
            for item in fs::read_dir(from)? {
                job.check()?;
                let item = item?;
                copy_tree(&item.path(), &to.join(item.file_name()), job)?;
            }
            File::open(to)?
        }
        Node::File(mut source, mut target) => {
            let mut buf = vec![0; CHUNK];
            loop {
                job.check()?;
                let n = source.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                target.write_all(&buf[..n])?;
                job.copied += n as u64;
                (job.progress)(job.copied);
            }
            target
        }
    };
    // Last, so that a read-only folder can still be filled.
    target.set_permissions(meta.permissions())?;
    if let Ok(modified) = meta.modified() {
        target.set_times(FileTimes::new().set_modified(modified))?;
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path, job: &mut Job) -> io::Result<()> {
    let meta = from.symlink_metadata()?;
    let node = create(from, to, &meta)?;
    fill(node, from, to, &meta, job)
}

fn remove(path: &Path) -> io::Result<()> {
    if path.symlink_metadata()?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Copies `from` into the folder `into` under a free name. A copy that fails or
/// is cancelled is removed again.
fn copy_into(from: &Path, into: &Path, job: &mut Job) -> io::Result<PathBuf> {
    let name = from.file_name().ok_or_else(|| io::Error::other("Nothing to copy"))?;
    let meta = from.symlink_metadata()?;
    for n in 1.. {
        let to = into.join(numbered(name, n, meta.is_dir()));
        match create(from, &to, &meta) {
            Ok(node) => {
                if let Err(e) = fill(node, from, &to, &meta, job) {
                    let _ = remove(&to);
                    return Err(e);
                }
                return Ok(to);
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// Copies or moves `from` into the folder `into` and returns where it ended up.
/// A move across drives removes the source only after the whole copy succeeded.
pub fn transfer(
    from: &Path,
    into: &Path,
    moving: bool,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> io::Result<PathBuf> {
    let meta = from.symlink_metadata()?;
    if meta.is_dir() && into.canonicalize()?.starts_with(from.canonicalize()?) {
        return Err(io::Error::other("A folder cannot go inside itself"));
    }
    let mut job = Job { cancel, copied: 0, progress };
    if !moving {
        return copy_into(from, into, &mut job);
    }
    if from.parent() == Some(into) {
        return Ok(from.to_owned());
    }
    let name = from.file_name().ok_or_else(|| io::Error::other("Nothing to move"))?;
    for n in 1.. {
        let to = into.join(numbered(name, n, meta.is_dir()));
        match rename_noreplace(from, &to) {
            Ok(()) => return Ok(to),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) if e.kind() == io::ErrorKind::CrossesDevices => break,
            Err(e) => return Err(e),
        }
    }
    let to = copy_into(from, into, &mut job)?;
    remove(from)
        .map_err(|e| io::Error::other(format!("Copied, but the original was not removed: {e}")))?;
    Ok(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Dir {
        fn new(base: &Path, tag: &str) -> Self {
            let root = base.join(format!("ferron-fm-ops-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("src/sub")).unwrap();
            fs::create_dir_all(root.join("dst")).unwrap();
            fs::write(root.join("src/a.txt"), "new").unwrap();
            fs::write(root.join("src/sub/b"), "deep").unwrap();
            symlink("a.txt", root.join("src/link")).unwrap();
            Self(root)
        }

        fn path(&self, p: &str) -> PathBuf {
            self.0.join(p)
        }

        fn read(&self, p: &str) -> String {
            fs::read_to_string(self.path(p)).unwrap()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(from: &Path, into: &Path, moving: bool) -> io::Result<PathBuf> {
        transfer(from, into, moving, &AtomicBool::new(false), &mut |_| {})
    }

    #[test]
    fn folder_size_counts_files_but_not_link_targets() {
        let d = Dir::new(&std::env::temp_dir(), "size");
        let link = fs::symlink_metadata(d.path("src/link")).unwrap().len();
        let (total, complete) = folder_size(&d.path("src"), &AtomicBool::new(false), &mut |_| {});
        assert_eq!((total, complete), (3 + 4 + link, true));
    }

    #[test]
    fn new_folders_are_numbered() {
        let d = Dir::new(&std::env::temp_dir(), "newdir");
        assert_eq!(new_folder(&d.path("dst")).unwrap(), d.path("dst/New folder"));
        assert_eq!(new_folder(&d.path("dst")).unwrap(), d.path("dst/New folder (2)"));
    }

    #[test]
    fn copy_never_overwrites() {
        let d = Dir::new(&std::env::temp_dir(), "copy");
        fs::write(d.path("dst/a.txt"), "old").unwrap();
        let to = run(&d.path("src/a.txt"), &d.path("dst"), false).unwrap();
        assert_eq!(to, d.path("dst/a (2).txt"));
        assert_eq!((d.read("dst/a.txt"), d.read("dst/a (2).txt")), ("old".into(), "new".into()));
        assert_eq!(d.read("src/a.txt"), "new");
    }

    #[test]
    fn copies_a_folder_with_its_links_as_links() {
        let d = Dir::new(&std::env::temp_dir(), "tree");
        run(&d.path("src"), &d.path("dst"), false).unwrap();
        assert_eq!(d.read("dst/src/sub/b"), "deep");
        assert_eq!(fs::read_link(d.path("dst/src/link")).unwrap(), Path::new("a.txt"));
    }

    #[test]
    fn a_folder_cannot_go_into_itself() {
        let d = Dir::new(&std::env::temp_dir(), "self");
        for moving in [false, true] {
            assert!(run(&d.path("src"), &d.path("src/sub"), moving).is_err());
        }
        assert_eq!(d.read("src/sub/b"), "deep");
    }

    #[test]
    fn move_keeps_both_files_on_a_name_clash() {
        let d = Dir::new(&std::env::temp_dir(), "move");
        fs::write(d.path("dst/a.txt"), "old").unwrap();
        run(&d.path("src/a.txt"), &d.path("dst"), true).unwrap();
        assert!(!d.path("src/a.txt").exists());
        assert_eq!((d.read("dst/a.txt"), d.read("dst/a (2).txt")), ("old".into(), "new".into()));
    }

    #[test]
    fn a_cancelled_copy_leaves_nothing_behind() {
        let d = Dir::new(&std::env::temp_dir(), "cancel");
        let cancel = AtomicBool::new(false);
        let result = transfer(&d.path("src"), &d.path("dst"), false, &cancel, &mut |_| {
            cancel.store(true, Ordering::Relaxed)
        });
        assert!(result.is_err());
        assert!(!d.path("dst/src").exists());
        assert_eq!(d.read("src/a.txt"), "new");
    }

    /// `/dev/shm` is its own filesystem, so this takes the copy-then-remove path.
    #[test]
    fn moves_across_filesystems() {
        let from = Dir::new(Path::new("/dev/shm"), "cross-from");
        let to = Dir::new(Path::new(env!("CARGO_MANIFEST_DIR")), "cross-to");
        run(&from.path("src"), &to.path("dst"), true).unwrap();
        assert!(!from.path("src").exists());
        assert_eq!(to.read("dst/src/sub/b"), "deep");
    }

    #[test]
    fn rename_refuses_to_replace_or_escape() {
        let d = Dir::new(&std::env::temp_dir(), "rename");
        fs::write(d.path("src/other"), "keep").unwrap();
        assert!(rename(&d.path("src/a.txt"), "other").is_err());
        assert!(rename(&d.path("src/a.txt"), "../x").is_err());
        assert!(rename(&d.path("src/a.txt"), "..").is_err());
        assert_eq!(d.read("src/other"), "keep");
        rename(&d.path("src/a.txt"), "c.txt").unwrap();
        assert_eq!(d.read("src/c.txt"), "new");
    }
}
