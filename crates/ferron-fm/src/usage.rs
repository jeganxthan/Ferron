//! Disk usage as a tree, largest first: where the space has gone.

use std::collections::HashSet;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Below the top folder, anything smaller is only counted into a total. This
/// bounds the memory used by how much is stored, not by how many files.
const LISTED_FROM: u64 = 1 << 20;

pub struct Node {
    pub name: OsString,
    /// Space taken on disk, including everything inside.
    pub size: u64,
    pub is_dir: bool,
    pub open: bool,
    /// Stands for this many smaller files, and so has no path of its own.
    pub summed: usize,
    pub children: Vec<Node>,
}

#[derive(Default)]
struct Walk {
    device: u64,
    /// Hard-linked files already counted.
    seen: HashSet<u64>,
    files: u64,
    bytes: u64,
    unreadable: u64,
    depth: usize,
}

fn leaf(name: OsString, size: u64) -> Node {
    Node {
        name,
        size,
        is_dir: false,
        open: false,
        summed: 0,
        children: Vec::new(),
    }
}

fn folder(
    path: &Path,
    name: OsString,
    own: u64,
    walk: &mut Walk,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Node {
    let mut children = Vec::new();
    let (mut total, mut summed, mut rest) = (own, 0, 0);
    let top = walk.depth == 0;
    let listed = |size: u64| top || size >= LISTED_FROM;
    match fs::read_dir(path) {
        Ok(items) => {
            for item in items {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                // Neither call follows a symlink.
                let Ok((item, meta)) = item.and_then(|i| i.metadata().map(|m| (i, m))) else {
                    walk.unreadable += 1;
                    continue;
                };
                let size = meta.blocks() * 512;
                if meta.is_dir() {
                    // Another drive is not this drive's space.
                    if meta.dev() == walk.device {
                        walk.depth += 1;
                        let child =
                            folder(&item.path(), item.file_name(), size, walk, cancel, progress);
                        walk.depth -= 1;
                        total += child.size;
                        if listed(child.size) {
                            children.push(child);
                        } else {
                            (summed, rest) = (summed + 1, rest + child.size);
                        }
                    }
                } else if meta.nlink() == 1 || walk.seen.insert(meta.ino()) {
                    walk.files += 1;
                    walk.bytes += size;
                    total += size;
                    if listed(size) {
                        children.push(leaf(item.file_name(), size));
                    } else {
                        (summed, rest) = (summed + 1, rest + size);
                    }
                }
            }
        }
        Err(_) => walk.unreadable += 1,
    }
    progress(walk.files, walk.bytes);
    if summed > 0 {
        let noun = if summed == 1 { "item" } else { "items" };
        let mut others = leaf(format!("{summed} smaller {noun}").into(), rest);
        others.summed = summed;
        children.push(others);
    }
    children.sort_by_key(|c| std::cmp::Reverse(c.size));
    children.shrink_to_fit();
    Node {
        name,
        size: total,
        is_dir: true,
        open: false,
        summed: 0,
        children,
    }
}

/// Walks `dir` on the calling thread. `None` if it was cancelled. The number
/// counts what could not be read.
pub fn scan(
    dir: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, u64),
) -> Option<(Node, u64)> {
    let meta = fs::metadata(dir).ok()?;
    let mut walk = Walk {
        device: meta.dev(),
        ..Walk::default()
    };
    let name = dir.file_name().unwrap_or(dir.as_os_str()).to_owned();
    let mut root = folder(dir, name, meta.blocks() * 512, &mut walk, cancel, progress);
    root.open = true;
    (!cancel.load(Ordering::Relaxed)).then_some((root, walk.unreadable))
}

pub struct Row<'a> {
    pub depth: usize,
    pub node: &'a Node,
    /// The size of the folder this is in, for its share.
    pub parent: u64,
}

/// The state of the disk usage view.
pub struct Session {
    pub id: u64,
    pub dir: PathBuf,
    pub cancel: Arc<AtomicBool>,
    /// Files and bytes counted so far.
    pub counted: (u64, u64),
    pub unreadable: u64,
    pub root: Option<Node>,
    pub selected: usize,
    pub scroll: f64,
}

impl Drop for Session {
    /// Closing the view stops the walk.
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

fn flatten<'a>(node: &'a Node, depth: usize, parent: u64, out: &mut Vec<Row<'a>>) {
    out.push(Row {
        depth,
        node,
        parent,
    });
    if node.open {
        for child in &node.children {
            flatten(child, depth + 1, node.size, out);
        }
    }
}

/// The node on visible row `left`, with the names leading to it.
fn find<'a>(node: &'a mut Node, left: &mut usize, path: &mut PathBuf) -> Option<&'a mut Node> {
    if *left == 0 {
        return Some(node);
    }
    *left -= 1;
    if node.open {
        for child in &mut node.children {
            path.push(&child.name);
            if let Some(found) = find(child, left, path) {
                return Some(found);
            }
            path.pop();
        }
    }
    None
}

impl Session {
    pub fn new(id: u64, dir: PathBuf) -> Self {
        Self {
            id,
            dir,
            cancel: Arc::default(),
            counted: (0, 0),
            unreadable: 0,
            root: None,
            selected: 0,
            scroll: 0.0,
        }
    }

    pub fn rows(&self) -> Vec<Row<'_>> {
        let mut out = Vec::new();
        if let Some(root) = &self.root {
            flatten(root, 0, root.size, &mut out);
        }
        out
    }

    fn at(&mut self, row: usize) -> Option<(&mut Node, PathBuf)> {
        let mut path = self.dir.clone();
        let mut left = row;
        let node = find(self.root.as_mut()?, &mut left, &mut path)?;
        Some((node, path))
    }

    pub fn toggle(&mut self, row: usize) {
        if let Some((node, _)) = self.at(row) {
            node.open = node.is_dir && !node.open;
        }
    }

    /// Right arrow: open a closed folder, otherwise step into it.
    pub fn expand(&mut self) {
        let Some((node, _)) = self.at(self.selected) else {
            return;
        };
        if node.is_dir && !node.open {
            node.open = true;
        } else if node.is_dir && !node.children.is_empty() {
            self.selected += 1;
        }
    }

    /// Left arrow: close an open folder, otherwise go to the one containing it.
    pub fn collapse(&mut self) {
        if let Some((node, _)) = self.at(self.selected)
            && node.open
        {
            node.open = false;
            return;
        }
        let rows = self.rows();
        let Some(depth) = rows.get(self.selected).map(|r| r.depth) else {
            return;
        };
        let parent = rows[..self.selected].iter().rposition(|r| r.depth < depth);
        self.selected = parent.unwrap_or(self.selected);
    }

    /// The folder to show the selected row in, and the name to select there.
    pub fn location(&mut self) -> Option<(PathBuf, Option<OsString>)> {
        let dir = self.dir.clone();
        let (node, path) = self.at(self.selected)?;
        let summed = node.summed > 0;
        let parent = path.parent()?.to_path_buf();
        if path == dir {
            Some((dir, None))
        } else if summed {
            Some((parent, None))
        } else {
            Some((parent, path.file_name().map(ToOwned::to_owned)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_add_up_largest_first_and_small_items_are_summed() {
        let root = std::env::temp_dir().join(format!("ferron-fm-usage-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("big")).unwrap();
        fs::write(root.join("big/data"), vec![1; 3_000_000]).unwrap();
        fs::hard_link(root.join("big/data"), root.join("big/again")).unwrap();
        for i in 0..3 {
            fs::write(root.join(format!("big/tiny{i}")), "x").unwrap();
            fs::write(root.join(format!("f{i}")), "x").unwrap();
        }
        let (tree, unreadable) = scan(&root, &AtomicBool::new(false), &mut |_, _| {}).unwrap();
        assert_eq!((unreadable, tree.children.len()), (0, 4));
        let big = &tree.children[0];
        assert_eq!(big.name, "big");
        // The hard link is not counted twice, and the tiny files are summed.
        assert_eq!((big.children.len(), big.children[1].summed), (2, 3));
        assert!(big.size >= 3_000_000 && big.size < 6_000_000);

        let mut session = Session::new(1, root.clone());
        session.root = Some(tree);
        session.selected = 1;
        session.expand();
        session.expand();
        let (dir, name) = session.location().unwrap();
        assert_eq!((dir, name.unwrap()), (root.join("big"), big_file(&session)));
        session.collapse();
        assert_eq!(session.selected, 1);
        assert!(scan(&root, &AtomicBool::new(true), &mut |_, _| {}).is_none());
        fs::remove_dir_all(&root).unwrap();
    }

    fn big_file(session: &Session) -> OsString {
        session.root.as_ref().unwrap().children[0].children[0]
            .name
            .clone()
    }
}
