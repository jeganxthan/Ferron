//! Folder sizes kept between runs. A folder whose date is unchanged has the
//! same entries as before, so only its subfolders need looking at; files that
//! grew in place are caught by the full recount made while the machine is idle.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How often the idle recount is worth repeating.
const RECOUNT_EVERY: Duration = Duration::from_secs(20 * 3600);
/// An interrupted recount older than this is started again.
const RESUME_RECOUNT: u64 = 2 * 24 * 3600;

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Record {
    /// The folder's date when it was listed, in seconds and nanoseconds.
    modified: (i64, i64),
    /// When it was listed, in Unix seconds.
    listed: u64,
    /// Bytes of the files directly inside.
    own: u64,
    /// The subfolders on the same drive.
    folders: Vec<OsString>,
    pub total: u64,
    /// The oldest listing that went into `total`; zero if there is no total yet.
    pub counted: u64,
    pub complete: bool,
}

pub type Records = HashMap<PathBuf, Record>;

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |t| t.as_secs())
}

pub struct Walked {
    pub records: Records,
    /// False if cancelled: the records then hold listings but no totals.
    pub finished: bool,
}

/// Counts `root` and everything under it. A folder is not listed again if `old`
/// has it unchanged and listed at `since` or later.
pub fn walk(
    root: &Path,
    old: &Records,
    since: u64,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Walked {
    let device = fs::symlink_metadata(root)
        .map(|m| m.dev())
        .unwrap_or_default();
    let now = now();
    // Every folder comes after the one containing it.
    let mut found: Vec<(PathBuf, usize, Record)> = Vec::new();
    let mut waiting = vec![(root.to_path_buf(), usize::MAX)];
    let mut sum = 0;
    while let Some((path, parent)) = waiting.pop() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        // Another drive, or no longer a folder.
        if !meta.is_dir() || meta.dev() != device {
            continue;
        }
        let modified = (meta.mtime(), meta.mtime_nsec());
        let unchanged = old
            .get(&path)
            .filter(|r| r.complete && r.modified == modified && r.listed >= since);
        let mut record = match unchanged {
            Some(known) => known.clone(),
            None => list(
                &path,
                device,
                cancel,
                Record {
                    modified,
                    listed: now,
                    complete: true,
                    ..Record::default()
                },
            ),
        };
        // A listing cut short must not be remembered.
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        record.total = record.own;
        record.counted = record.listed;
        sum += record.own;
        progress(sum);
        let index = found.len();
        waiting.extend(record.folders.iter().map(|name| (path.join(name), index)));
        found.push((path, parent, record));
    }
    let finished = waiting.is_empty() && !cancel.load(Ordering::Relaxed);
    if !finished {
        for (_, _, record) in &mut found {
            (record.total, record.counted) = (0, 0);
        }
    }
    for index in (1..found.len()).rev().filter(|_| finished) {
        let (parent, total, counted, complete) = {
            let (_, parent, r) = &found[index];
            (*parent, r.total, r.counted, r.complete)
        };
        let into = &mut found[parent].2;
        into.total += total;
        into.counted = into.counted.min(counted);
        into.complete &= complete;
    }
    Walked {
        records: found.into_iter().map(|(p, _, r)| (p, r)).collect(),
        finished,
    }
}

fn list(path: &Path, device: u64, cancel: &AtomicBool, mut record: Record) -> Record {
    let Ok(items) = fs::read_dir(path) else {
        record.complete = false;
        return record;
    };
    for item in items {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        // Does not follow symlinks.
        match item.and_then(|i| Ok((i.metadata()?, i))) {
            Ok((meta, item)) if meta.is_dir() => {
                if meta.dev() == device {
                    record.folders.push(item.file_name());
                }
            }
            Ok((meta, _)) => record.own += meta.len(),
            Err(_) => record.complete = false,
        }
    }
    record
}

/// Fields are separated by NUL, which no name can contain.
fn encode(records: &Records) -> Vec<u8> {
    let mut out = Vec::new();
    for (path, r) in records {
        let numbers = [
            r.modified.0.to_string(),
            r.modified.1.to_string(),
            r.listed.to_string(),
            r.own.to_string(),
            r.total.to_string(),
            r.counted.to_string(),
            u8::from(r.complete).to_string(),
            r.folders.len().to_string(),
        ];
        out.extend_from_slice(path.as_os_str().as_bytes());
        out.push(0);
        for number in numbers {
            out.extend_from_slice(number.as_bytes());
            out.push(0);
        }
        for name in &r.folders {
            out.extend_from_slice(name.as_bytes());
            out.push(0);
        }
    }
    out
}

/// The records `keep` wants. Anything after damage is dropped.
fn decode(data: &[u8], keep: impl Fn(&Path) -> bool) -> Records {
    fn number<'a, T: std::str::FromStr>(fields: &mut impl Iterator<Item = &'a [u8]>) -> Option<T> {
        std::str::from_utf8(fields.next()?).ok()?.parse().ok()
    }
    let mut records = Records::new();
    let mut fields = data.split(|&b| b == 0);
    let mut next = || -> Option<()> {
        let path = Path::new(OsStr::from_bytes(fields.next().filter(|p| !p.is_empty())?));
        let mut record = Record {
            modified: (number(&mut fields)?, number(&mut fields)?),
            listed: number(&mut fields)?,
            own: number(&mut fields)?,
            total: number(&mut fields)?,
            counted: number(&mut fields)?,
            complete: number::<u8>(&mut fields)? == 1,
            folders: Vec::new(),
        };
        let folders: usize = number(&mut fields)?;
        let wanted = keep(path);
        for _ in 0..folders {
            let name = fields.next()?;
            if wanted {
                record.folders.push(OsStr::from_bytes(name).to_owned());
            }
        }
        if wanted {
            records.insert(path.to_path_buf(), record);
        }
        Some(())
    };
    while next().is_some() {}
    records
}

/// The cache file. It can always be rebuilt.
#[derive(Clone)]
pub struct Store(PathBuf);

impl Store {
    pub fn new(home: &Path) -> Self {
        let cache =
            std::env::var_os("XDG_CACHE_HOME").map_or_else(|| home.join(".cache"), PathBuf::from);
        Self(cache.join("ferron-fm/sizes"))
    }

    pub fn load(&self, keep: impl Fn(&Path) -> bool) -> Records {
        fs::read(&self.0).map_or_else(|_| Records::new(), |data| decode(&data, keep))
    }

    /// Replaces what is known under each of `roots` with `found`.
    pub fn save(&self, roots: &[PathBuf], found: Records) -> io::Result<()> {
        self.rewrite(|all| {
            all.retain(|path, _| !roots.iter().any(|r| path.starts_with(r)));
            all.extend(found);
        })
    }

    /// Adds the listings of an interrupted walk, so the next one need not
    /// repeat them. Sizes already known stay until a walk finishes.
    pub fn keep(&self, listed: Records) -> io::Result<()> {
        if listed.is_empty() {
            return Ok(());
        }
        self.rewrite(|all| {
            for (path, mut record) in listed {
                if let Some(known) = all.get(&path) {
                    (record.total, record.counted) = (known.total, known.counted);
                }
                all.insert(path, record);
            }
        })
    }

    fn rewrite(&self, change: impl FnOnce(&mut Records)) -> io::Result<()> {
        if let Some(parent) = self.0.parent() {
            fs::create_dir_all(parent)?;
        }
        // The window and the idle recount must not overwrite each other.
        let lock = File::create(self.0.with_extension("lock"))?;
        lock.lock()?;
        let mut all = self.load(|_| true);
        change(&mut all);
        let temporary = self.0.with_extension("new");
        File::create(&temporary)?.write_all(&encode(&all))?;
        fs::rename(temporary, &self.0)
    }

    /// Counts everything cached again from scratch, if that is due. Stopping
    /// it keeps what was listed, and the next run carries on from there.
    pub fn recount(&self, cancel: &AtomicBool) -> io::Result<()> {
        let done = self.0.with_extension("recounted");
        let age = fs::metadata(&done)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok());
        if age.is_some_and(|a| a < RECOUNT_EVERY) {
            return Ok(());
        }
        let known = self.load(|_| true);
        if known.is_empty() {
            return Ok(());
        }
        // When this round began: anything listed since need not be listed again.
        let mark = self.0.with_extension("recounting");
        let began = fs::read_to_string(&mark)
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok())
            .filter(|&t| now().saturating_sub(t) < RESUME_RECOUNT);
        let since = match began {
            Some(since) => since,
            None => {
                // Times are whole seconds: one listed just before must not count.
                let since = now() + 1;
                fs::write(&mark, since.to_string())?;
                since
            }
        };
        // The folders not inside another known one.
        let roots: Vec<PathBuf> = known
            .keys()
            .filter(|p| !p.ancestors().skip(1).any(|a| known.contains_key(a)))
            .cloned()
            .collect();
        for root in roots {
            let found = walk(&root, &known, since, cancel, &mut |_| {});
            if !found.finished {
                return self.keep(found.records);
            }
            // A folder that has gone is forgotten.
            self.save(std::slice::from_ref(&root), found.records)?;
        }
        let _ = fs::remove_file(mark);
        File::create(done).map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn total(records: &Records, path: &Path) -> u64 {
        records[path].total
    }

    #[test]
    fn unchanged_folders_are_not_listed_again_and_changes_are_found() {
        let root = std::env::temp_dir().join(format!("ferron-fm-sizes-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("tree/a/b")).unwrap();
        fs::write(root.join("tree/a/one"), "123").unwrap();
        fs::write(root.join("tree/a/b/two"), "4567").unwrap();
        let tree = root.join("tree");
        let go = AtomicBool::new(false);
        let count = |old: &Records, fresh: bool| {
            let since = if fresh { now() + 1 } else { 0 };
            walk(&tree, old, since, &go, &mut |_| {}).records
        };

        let first = count(&Records::new(), false);
        assert_eq!(
            (total(&first, &tree), total(&first, &tree.join("a/b"))),
            (7, 4)
        );

        // A new file changes its folder's date, deep down.
        std::thread::sleep(Duration::from_millis(20));
        fs::write(root.join("tree/a/b/three"), "89").unwrap();
        assert_eq!(total(&count(&first, false), &tree), 9);

        // Growing in place changes no folder: only a fresh count sees it.
        let second = count(&first, false);
        fs::write(root.join("tree/a/one"), "123456").unwrap();
        assert_eq!(total(&count(&second, false), &tree), 9);
        assert_eq!(total(&count(&second, true), &tree), 12);

        let store = Store(root.join("cache/sizes"));
        store
            .save(std::slice::from_ref(&tree), second.clone())
            .unwrap();
        assert_eq!(store.load(|_| true), second);
        assert_eq!(store.load(|p| p.parent() == Some(&tree)).len(), 1);
        Store(root.join("nothing/sizes")).recount(&go).unwrap();
        store.recount(&go).unwrap();
        assert_eq!(total(&store.load(|_| true), &tree), 12);

        // Stopped part of the way: the listings are kept, the old sizes stand.
        let stop = AtomicBool::new(false);
        let part = walk(&tree, &Records::new(), 0, &stop, &mut |_| {
            stop.store(true, Ordering::Relaxed)
        });
        assert!(!part.finished);
        assert_eq!(part.records.len(), 1);
        store.keep(part.records.clone()).unwrap();
        assert_eq!(total(&store.load(|_| true), &tree), 12);
        let new = Store(root.join("new/sizes"));
        new.keep(part.records.clone()).unwrap();
        assert_eq!(new.load(|_| true)[&tree].counted, 0);
        // Carrying on does not list that folder again.
        let mut marked = part.records;
        marked.get_mut(&tree).unwrap().own = 1000;
        let resumed = walk(&tree, &marked, 0, &go, &mut |_| {});
        assert!(resumed.finished);
        assert_eq!(total(&resumed.records, &tree), 1012);
        fs::remove_dir_all(&root).unwrap();
    }
}
