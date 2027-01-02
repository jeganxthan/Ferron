//! Copying or moving a set of files into a folder, asking first if any name is
//! already taken there.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use crate::undo::Step;
use crate::{Done, describe, ops};

#[derive(Clone, Copy)]
pub enum Policy {
    /// The old one goes to the Trash.
    Replace,
    Skip,
    KeepBoth,
}

/// A transfer, as asked for.
pub struct Transfer {
    pub paths: Vec<PathBuf>,
    pub into: PathBuf,
    pub moving: bool,
    /// Say what happened when it is done, as for a drop.
    pub announce: bool,
}

impl Transfer {
    /// What is already where `from` would go. Copying or moving something onto
    /// itself is no clash.
    fn taken(&self, from: &Path) -> Option<PathBuf> {
        let there = self.into.join(from.file_name()?);
        (there != from && there.symlink_metadata().is_ok()).then_some(there)
    }

    pub fn clashes(&self) -> usize {
        self.paths
            .iter()
            .filter(|p| self.taken(p).is_some())
            .count()
    }

    /// Runs it, or hands it back to be asked about if `policy` is needed.
    pub fn run(
        self,
        policy: Option<Policy>,
        cancel: &AtomicBool,
        progress: &mut dyn FnMut(u64),
    ) -> Done {
        if policy.is_none() && self.clashes() > 0 {
            return Done {
                ask: Some(self),
                ..Done::from(Ok(()))
            };
        }
        let mut done = Done::from(Ok(()));
        let (mut before, mut replaced, mut moved, mut added) =
            (0, Vec::new(), Vec::new(), Vec::new());
        let mut skipped = 0;
        for (i, from) in self.paths.iter().enumerate() {
            let mut item = 0;
            let result = (|| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(io::Error::other("Cancelled"));
                }
                if let Some(there) = self.taken(from) {
                    match policy {
                        Some(Policy::Skip) => return Ok(None),
                        Some(Policy::Replace) => {
                            // Trashing that would take the source with it.
                            if from.starts_with(&there) {
                                return Err(io::Error::other("It is inside what it would replace"));
                            }
                            ops::trash(std::slice::from_ref(&there))?;
                            replaced.push(there);
                        }
                        _ => {}
                    }
                }
                ops::transfer(from, &self.into, self.moving, cancel, &mut |bytes| {
                    item = bytes;
                    progress(before + bytes);
                })
                .map(Some)
            })();
            before += item;
            match result {
                Ok(None) => skipped += 1,
                // Moved to where it already was.
                Ok(Some(to)) if to == *from => {}
                Ok(Some(to)) => {
                    if self.moving {
                        done.moved.push(from.clone());
                        moved.push((from.clone(), to.clone()));
                    } else {
                        added.push(to.clone());
                    }
                    done.select = Some(to);
                }
                // Stop at the first failure and say how far it got.
                Err(e) => {
                    let name = describe(std::slice::from_ref(from));
                    done.error = Some(format!("{name}: {e} ({i} of {} done)", self.paths.len()));
                    break;
                }
            }
        }
        let count = moved.len() + added.len();
        if self.announce && done.error.is_none() && count > 0 {
            let verb = if self.moving { "Moved" } else { "Copied" };
            let skipped = match skipped {
                0 => String::new(),
                n => format!(", skipped {n}"),
            };
            done.note = Some(format!(
                "{verb} {count} to {}{skipped}",
                self.into.display()
            ));
        }
        let mut steps = Vec::new();
        if !replaced.is_empty() {
            steps.push(Step::Trashed(replaced));
        }
        if !moved.is_empty() {
            steps.push(Step::Moved(moved));
        }
        if !added.is_empty() {
            steps.push(Step::Added(added));
        }
        done.undo = (!steps.is_empty()).then_some(Step::Several(steps));
        done
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn a_taken_name_is_asked_about_then_kept_or_skipped() {
        let d = std::env::temp_dir().join(format!("ferron-fm-clash-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("from")).unwrap();
        fs::create_dir_all(d.join("into")).unwrap();
        fs::write(d.join("from/a"), "new").unwrap();
        fs::write(d.join("into/a"), "old").unwrap();
        let transfer = || Transfer {
            paths: vec![d.join("from/a")],
            into: d.join("into"),
            moving: false,
            announce: false,
        };
        let go = AtomicBool::new(false);
        let asked = transfer().run(None, &go, &mut |_| {});
        assert!(asked.ask.is_some() && asked.undo.is_none());
        let skipped = transfer().run(Some(Policy::Skip), &go, &mut |_| {});
        assert!(skipped.undo.is_none() && skipped.error.is_none());
        let kept = transfer().run(Some(Policy::KeepBoth), &go, &mut |_| {});
        assert_eq!(kept.select, Some(d.join("into/a (2)")));
        assert_eq!(fs::read_to_string(d.join("into/a")).unwrap(), "old");
        // Onto itself is no clash.
        let own = Transfer {
            paths: vec![d.join("into/a")],
            into: d.join("into"),
            moving: true,
            announce: false,
        };
        assert_eq!(own.clashes(), 0);
        fs::remove_dir_all(&d).unwrap();
    }
}
