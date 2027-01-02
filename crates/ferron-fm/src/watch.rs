//! Says when the shown folder changes, using inotify.

use std::ffi::CString;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// Writes are reported when the file is closed, not for each one.
const CHANGES: u32 = libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_CLOSE_WRITE
    | libc::IN_ATTRIB
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// The inotify descriptor, shared with the event loop that polls it.
#[derive(Clone)]
pub struct Watcher {
    fd: Rc<OwnedFd>,
    watched: Option<(i32, PathBuf)>,
}

impl AsFd for Watcher {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }
}

impl Watcher {
    pub fn new() -> io::Result<Self> {
        // SAFETY: no pointers are passed.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor is new and nothing else owns it.
        Ok(Self {
            fd: Rc::new(unsafe { OwnedFd::from_raw_fd(fd) }),
            watched: None,
        })
    }

    /// Watches `dir` in place of the folder watched before.
    pub fn watch(&mut self, dir: &Path) {
        if self.watched.as_ref().is_some_and(|(_, d)| d == dir) {
            return;
        }
        if let Some((old, _)) = self.watched.take() {
            // SAFETY: no pointers are passed.
            unsafe { libc::inotify_rm_watch(self.fd.as_raw_fd(), old) };
        }
        let Ok(path) = CString::new(dir.as_os_str().as_bytes()) else {
            return;
        };
        // SAFETY: `path` is a terminated string that outlives the call.
        let id = unsafe { libc::inotify_add_watch(self.fd.as_raw_fd(), path.as_ptr(), CHANGES) };
        self.watched = (id >= 0).then(|| (id, dir.to_path_buf()));
    }

    /// Reads what is waiting. True if the watched folder changed.
    pub fn changed(&self) -> bool {
        let current = self.watched.as_ref().map(|w| w.0);
        let mut changed = false;
        let mut buffer = [0_u8; 4096];
        loop {
            // SAFETY: at most `buffer.len()` bytes are written into `buffer`.
            let read = unsafe {
                libc::read(
                    self.fd.as_raw_fd(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                )
            };
            let Ok(read @ 1..) = usize::try_from(read) else {
                return changed;
            };
            // Each event is four 32-bit fields, the last giving the name's length.
            let mut at = 0;
            while at + 16 <= read {
                let field =
                    |i: usize| u32::from_ne_bytes(std::array::from_fn(|b| buffer[at + i * 4 + b]));
                let (id, mask, length) = (field(0) as i32, field(1), field(3) as usize);
                let lost = mask & libc::IN_Q_OVERFLOW != 0;
                changed |= lost || (Some(id) == current && mask & CHANGES != 0);
                at += 16 + length;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_changes_in_the_watched_folder_only() {
        let root = std::env::temp_dir().join(format!("ferron-fm-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("a")).unwrap();
        std::fs::create_dir_all(root.join("b")).unwrap();
        let mut watcher = Watcher::new().unwrap();
        watcher.watch(&root.join("a"));
        assert!(!watcher.changed());
        std::fs::write(root.join("a/new"), "x").unwrap();
        assert!(watcher.changed());
        watcher.watch(&root.join("b"));
        std::fs::remove_file(root.join("a/new")).unwrap();
        assert!(!watcher.changed());
        std::fs::create_dir(root.join("b/sub")).unwrap();
        assert!(watcher.changed());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
