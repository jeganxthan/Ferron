//! What the window shows, with no Wayland or drawing in it.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

pub struct Entry {
    pub name: OsString,
    pub label: String,
    key: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<SystemTime>,
}

/// A folder to be read away from the UI thread.
pub struct Request {
    pub id: u64,
    pub dir: PathBuf,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Modified,
    Type,
    Size,
}

#[derive(Clone, Copy)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

/// Names in the order a person would put them: `file2` before `file10`.
fn natural(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a, b);
    loop {
        let (Some(c), Some(d)) = (x.chars().next(), y.chars().next()) else {
            return x.len().cmp(&y.len()).then_with(|| a.cmp(b));
        };
        if c.is_ascii_digit() && d.is_ascii_digit() {
            let digits = |s: &str| s.bytes().take_while(u8::is_ascii_digit).count();
            let (i, j) = (digits(x), digits(y));
            let (m, n) = (
                x[..i].trim_start_matches('0'),
                y[..j].trim_start_matches('0'),
            );
            let order = m.len().cmp(&n.len()).then_with(|| m.cmp(n));
            if order != Ordering::Equal {
                return order;
            }
            (x, y) = (&x[i..], &y[j..]);
        } else if c != d {
            return c.cmp(&d);
        } else {
            (x, y) = (&x[c.len_utf8()..], &y[d.len_utf8()..]);
        }
    }
}

fn extension(entry: &Entry) -> &str {
    match entry.key.rfind('.') {
        Some(dot) if dot > 0 => &entry.key[dot + 1..],
        _ => "",
    }
}

/// Folders stay above files whichever way round the order is.
fn compare(a: &Entry, b: &Entry, sort: Sort, folders: &HashMap<OsString, u64>) -> Ordering {
    let by = match sort.key {
        SortKey::Name => natural(&a.key, &b.key),
        SortKey::Modified => a.modified.cmp(&b.modified),
        SortKey::Type => extension(a).cmp(extension(b)),
        // A folder's own size says nothing about what is in it. Folders not
        // yet counted go after the counted ones, whichever way round.
        SortKey::Size if a.is_dir && b.is_dir => match (folders.get(&a.name), folders.get(&b.name))
        {
            (Some(x), Some(y)) => x.cmp(y),
            (x, y) => {
                return y
                    .is_some()
                    .cmp(&x.is_some())
                    .then_with(|| natural(&a.key, &b.key));
            }
        },
        SortKey::Size => a.size.cmp(&b.size),
    };
    let by = if sort.descending { by.reverse() } else { by };
    b.is_dir
        .cmp(&a.is_dir)
        .then(by)
        .then_with(|| natural(&a.key, &b.key))
}

enum Step {
    Open,
    Back,
    Forward,
    Reload,
    /// A reload nobody asked for, which must leave everything as it was.
    Refresh,
}

struct Pending {
    id: u64,
    dir: PathBuf,
    step: Step,
    select: Option<OsString>,
}

/// Lists a folder with each entry's size and time, describing what a symlink
/// leads to. Runs on a worker thread.
pub fn read_entries(dir: &Path) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for item in fs::read_dir(dir)? {
        let Ok(item) = item else { continue };
        let meta = match item.file_type() {
            Ok(t) if t.is_symlink() => fs::metadata(item.path()).or_else(|_| item.metadata()),
            _ => item.metadata(),
        };
        let is_dir = meta.as_ref().is_ok_and(|m| m.is_dir());
        let size = meta.as_ref().map_or(0, |m| m.len());
        let modified = meta.ok().and_then(|m| m.modified().ok());
        let name = item.file_name();
        let label = name.to_string_lossy().into_owned();
        let key = label.to_lowercase();
        entries.push(Entry {
            name,
            label,
            key,
            is_dir,
            size,
            modified,
        });
    }
    Ok(entries)
}

/// Lower is better: prefix, then substring, then letters in order.
fn rank(key: &str, query: &str) -> Option<u8> {
    if key.starts_with(query) {
        Some(0)
    } else if key.contains(query) {
        Some(1)
    } else {
        let mut rest = key.chars();
        query.chars().all(|q| rest.any(|k| k == q)).then_some(2)
    }
}

struct Place {
    dir: PathBuf,
    selected: Option<OsString>,
}

pub struct Browser {
    pub dir: PathBuf,
    pub query: String,
    pub selected: usize,
    pub show_hidden: bool,
    pub sort: Sort,
    /// Counted sizes of the folders listed, for sorting by size.
    folder_sizes: HashMap<OsString, u64>,
    pub error: Option<String>,
    entries: Vec<Entry>,
    visible: Vec<usize>,
    back: Vec<Place>,
    forward: Vec<Place>,
    pending: Option<Pending>,
    /// Several chosen rows. `None` means just the row under the cursor.
    marked: Option<HashSet<OsString>>,
    /// Where a Shift range starts; only meaningful while rows are marked.
    anchor: usize,
    request: Option<Request>,
    last_id: u64,
}

impl Browser {
    pub fn new(dir: PathBuf) -> Self {
        let mut browser = Self {
            dir: dir.clone(),
            query: String::new(),
            selected: 0,
            show_hidden: false,
            folder_sizes: HashMap::new(),
            sort: Sort {
                key: SortKey::Name,
                descending: false,
            },
            error: None,
            entries: Vec::new(),
            visible: Vec::new(),
            back: Vec::new(),
            forward: Vec::new(),
            pending: None,
            marked: None,
            anchor: 0,
            request: None,
            last_id: 0,
        };
        browser.ask(dir, Step::Reload, None);
        browser
    }

    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn row(&self, index: usize) -> Option<&Entry> {
        self.visible.get(index).map(|&i| &self.entries[i])
    }

    pub fn can_go_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_go_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Nothing while another folder is on its way, so that no action lands on
    /// a row from the folder being left.
    pub fn selected_path(&self) -> Option<PathBuf> {
        if self.loading() {
            return None;
        }
        self.row(self.selected).map(|e| self.dir.join(&e.name))
    }

    pub fn loading(&self) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| !matches!(p.step, Step::Reload | Step::Refresh))
    }

    /// The folder to read next, once.
    pub fn take_request(&mut self) -> Option<Request> {
        self.request.take()
    }

    fn selected_name(&self) -> Option<OsString> {
        self.row(self.selected).map(|e| e.name.clone())
    }

    fn ask(&mut self, dir: PathBuf, step: Step, select: Option<OsString>) {
        self.last_id += 1;
        // Cleared now: what is typed while loading belongs to the new folder.
        if !matches!(step, Step::Reload | Step::Refresh) {
            self.query.clear();
        }
        self.error = None;
        self.request = Some(Request {
            id: self.last_id,
            dir: dir.clone(),
        });
        self.pending = Some(Pending {
            id: self.last_id,
            dir,
            step,
            select,
        });
    }

    fn select_name(&mut self, name: &OsString) {
        if let Some(i) = self
            .visible
            .iter()
            .position(|&i| &self.entries[i].name == name)
        {
            self.selected = i;
        }
    }

    /// Takes a finished read. Returns true if a different folder is now shown.
    /// Replies that a later request has replaced are ignored, and on failure
    /// the current folder and history stay as they are.
    pub fn loaded(&mut self, id: u64, result: io::Result<Vec<Entry>>) -> bool {
        let Some(pending) = self.pending.take_if(|p| p.id == id) else {
            return false;
        };
        let entries = match result {
            Ok(entries) => entries,
            Err(e) => {
                self.error = Some(format!("{}: {e}", pending.dir.display()));
                return false;
            }
        };
        let from = Place {
            dir: self.dir.clone(),
            selected: self.selected_name(),
        };
        let keep = self.selected;
        let refresh = matches!(pending.step, Step::Refresh);
        // What is chosen now, not what was when the read was asked for.
        let chosen = refresh.then(|| (self.selected_name(), self.marked.take()));
        match pending.step {
            Step::Open if self.dir != pending.dir => {
                self.back.push(from);
                self.forward.clear();
            }
            Step::Back => {
                self.back.pop();
                self.forward.push(from);
            }
            Step::Forward => {
                self.forward.pop();
                self.back.push(from);
            }
            _ => {}
        }
        let changed = self.dir != pending.dir;
        self.dir = pending.dir;
        if changed {
            self.folder_sizes.clear();
        }
        self.entries = entries;
        self.refilter();
        if matches!(pending.step, Step::Reload) {
            // Stay near a row that has gone, such as one just trashed.
            self.selected = keep.min(self.visible.len().saturating_sub(1));
        }
        if let Some(name) = pending.select {
            self.select_name(&name);
        }
        if let Some((name, mut marked)) = chosen {
            self.selected = keep.min(self.visible.len().saturating_sub(1));
            if let Some(name) = name {
                self.select_name(&name);
            }
            if let Some(marked) = &mut marked {
                let there: HashSet<&OsString> = self
                    .visible
                    .iter()
                    .map(|&i| &self.entries[i].name)
                    .collect();
                marked.retain(|n| there.contains(n));
            }
            self.marked = marked;
            self.anchor = self.selected;
        }
        changed
    }

    /// Opens `dir` with `name` selected.
    pub fn open_dir_selecting(&mut self, dir: PathBuf, name: Option<OsString>) {
        self.ask(dir, Step::Open, name);
    }

    pub fn open_dir(&mut self, dir: PathBuf) {
        self.ask(dir, Step::Open, None);
    }

    pub fn go_back(&mut self) {
        let Some(place) = self.back.last() else {
            return;
        };
        let (dir, selected) = (place.dir.clone(), place.selected.clone());
        self.ask(dir, Step::Back, selected);
    }

    pub fn go_forward(&mut self) {
        let Some(place) = self.forward.last() else {
            return;
        };
        let (dir, selected) = (place.dir.clone(), place.selected.clone());
        self.ask(dir, Step::Forward, selected);
    }

    pub fn go_parent(&mut self) {
        let Some(parent) = self.dir.parent().map(Path::to_path_buf) else {
            return;
        };
        let child = self.dir.file_name().map(ToOwned::to_owned);
        self.ask(parent, Step::Open, child);
    }

    /// Reads the shown folder again, then selects `select` or the current row.
    pub fn reload(&mut self, select: Option<OsString>) {
        // A folder already on its way will be fresh, and must not be replaced.
        if self.loading() {
            return;
        }
        let select = select.or_else(|| self.selected_name());
        self.ask(self.dir.clone(), Step::Reload, select);
    }

    /// Reads the folder again because it changed. False if a read is already
    /// on its way, which may have missed the change.
    pub fn refresh(&mut self) -> bool {
        if self.pending.is_some() {
            return false;
        }
        self.ask(self.dir.clone(), Step::Refresh, None);
        true
    }

    pub fn is_refresh(&self, id: u64) -> bool {
        self.pending
            .as_ref()
            .is_some_and(|p| p.id == id && matches!(p.step, Step::Refresh))
    }

    /// Sorts by `key`, or turns the order round if already sorted by it. The
    /// same rows stay chosen.
    pub fn sort_by(&mut self, key: SortKey) {
        let descending = if self.sort.key == key {
            !self.sort.descending
        } else {
            // Newest and largest first is what those are looked at for.
            matches!(key, SortKey::Modified | SortKey::Size)
        };
        self.sort = Sort { key, descending };
        self.reorder();
    }

    /// Takes counted folder sizes. True if that moved rows.
    pub fn set_folder_sizes(&mut self, sizes: impl IntoIterator<Item = (OsString, u64)>) -> bool {
        self.folder_sizes.extend(sizes);
        if self.sort.key != SortKey::Size {
            return false;
        }
        let before = self.visible.clone();
        self.reorder();
        self.visible != before
    }

    /// Sorts again, keeping the same rows chosen.
    fn reorder(&mut self) {
        let (name, marked) = (self.selected_name(), self.marked.take());
        self.refilter();
        if let Some(name) = name {
            self.select_name(&name);
        }
        self.marked = marked;
        self.anchor = self.selected;
    }

    pub fn push_query(&mut self, text: &str) {
        self.query.extend(text.chars().filter(|c| !c.is_control()));
        self.refilter();
    }

    pub fn pop_query(&mut self) {
        self.query.pop();
        self.refilter();
    }

    pub fn clear_query(&mut self) {
        self.query.clear();
        self.refilter();
    }

    pub fn toggle_hidden(&mut self) {
        self.show_hidden = !self.show_hidden;
        self.refilter();
    }

    pub fn move_selection(&mut self, by: isize) {
        self.select(self.selected.saturating_add_signed(by));
    }

    /// Puts the cursor on `row` and chooses only that.
    pub fn select(&mut self, row: usize) {
        self.marked = None;
        self.selected = row.min(self.visible.len().saturating_sub(1));
    }

    pub fn is_selected(&self, index: usize) -> bool {
        match &self.marked {
            Some(marked) => self.row(index).is_some_and(|e| marked.contains(&e.name)),
            None => index == self.selected,
        }
    }

    /// How many rows are marked, if any have been.
    pub fn marked(&self) -> Option<usize> {
        self.marked.as_ref().map(HashSet::len)
    }

    /// Every chosen path, in the order shown. Nothing while loading.
    pub fn selection(&self) -> Vec<PathBuf> {
        if self.loading() {
            return Vec::new();
        }
        (0..self.len())
            .filter(|&i| self.is_selected(i))
            .filter_map(|i| self.row(i).map(|e| self.dir.join(&e.name)))
            .collect()
    }

    /// Shift: marks from where the range started to `row`.
    pub fn extend_to(&mut self, row: usize) {
        if self.visible.is_empty() {
            return;
        }
        if self.marked.is_none() {
            self.anchor = self.selected;
        }
        self.selected = row.min(self.visible.len() - 1);
        let (from, to) = (
            self.anchor.min(self.selected),
            self.anchor.max(self.selected),
        );
        self.marked = Some(
            (from..=to)
                .filter_map(|i| self.row(i).map(|e| e.name.clone()))
                .collect(),
        );
    }

    /// Ctrl+click: adds or removes one row.
    pub fn toggle_mark(&mut self, row: usize) {
        let Some(name) = self.row(row).map(|e| e.name.clone()) else {
            return;
        };
        let current = self.selected_name();
        let marked = self
            .marked
            .get_or_insert_with(|| current.into_iter().collect());
        if !marked.remove(&name) {
            marked.insert(name);
        }
        self.selected = row;
        self.anchor = row;
    }

    pub fn select_all(&mut self) {
        self.marked = Some(
            self.visible
                .iter()
                .map(|&i| self.entries[i].name.clone())
                .collect(),
        );
        self.anchor = 0;
    }

    /// Returns false if nothing was marked.
    pub fn clear_marks(&mut self) -> bool {
        self.marked.take().is_some()
    }

    fn refilter(&mut self) {
        let query = self.query.to_lowercase();
        // A leading dot asks for hidden files.
        let hidden = self.show_hidden || query.starts_with('.');
        let mut found: Vec<(u8, usize)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| hidden || !e.key.starts_with('.'))
            .filter_map(|(i, e)| rank(&e.key, &query).map(|r| (r, i)))
            .collect();
        found.sort_by(|a, b| {
            compare(
                &self.entries[a.1],
                &self.entries[b.1],
                self.sort,
                &self.folder_sizes,
            )
        });
        // Stable, so the chosen order holds within a rank.
        found.sort_by_key(|&(r, _)| r);
        self.visible = found.into_iter().map(|(_, i)| i).collect();
        self.selected = 0;
        // Nothing stays chosen where it cannot be seen.
        self.marked = None;
    }
}

/// A one-line editor. The caret starts before the extension.
pub struct TextField {
    pub text: String,
    pub caret: usize,
    /// The whole text is selected: typing replaces it.
    pub whole: bool,
}

impl TextField {
    pub fn for_name(name: &str, is_dir: bool) -> Self {
        let dot = name.rfind('.').filter(|&i| i > 0 && !is_dir);
        Self {
            text: name.to_owned(),
            caret: dot.unwrap_or(name.len()),
            whole: false,
        }
    }

    fn before(&self) -> usize {
        self.text[..self.caret]
            .chars()
            .next_back()
            .map_or(0, char::len_utf8)
    }

    fn after(&self) -> usize {
        self.text[self.caret..]
            .chars()
            .next()
            .map_or(0, char::len_utf8)
    }

    fn erase_if_whole(&mut self) -> bool {
        let whole = std::mem::take(&mut self.whole);
        if whole {
            self.text.clear();
            self.caret = 0;
        }
        whole
    }

    pub fn insert(&mut self, text: &str) {
        if text.chars().any(|c| !c.is_control()) {
            self.erase_if_whole();
        }
        for c in text.chars().filter(|c| !c.is_control()) {
            self.text.insert(self.caret, c);
            self.caret += c.len_utf8();
        }
    }

    pub fn backspace(&mut self) {
        if !self.erase_if_whole() && self.caret > 0 {
            self.caret -= self.before();
            self.text.remove(self.caret);
        }
    }

    pub fn delete(&mut self) {
        if !self.erase_if_whole() && self.caret < self.text.len() {
            self.text.remove(self.caret);
        }
    }

    pub fn left(&mut self) {
        self.whole = false;
        self.caret -= self.before();
    }

    pub fn right(&mut self) {
        self.whole = false;
        self.caret += self.after();
    }

    pub fn home(&mut self) {
        self.whole = false;
        self.caret = 0;
    }

    pub fn end(&mut self) {
        self.whole = false;
        self.caret = self.text.len();
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum Swipe {
    Back,
    Forward,
}

/// Turns two-finger scroll deltas into at most one navigation per gesture.
#[derive(Default)]
pub struct SwipeTracker {
    x: f64,
    y: f64,
    fired: bool,
    last_ms: u32,
}

const SWIPE_DISTANCE: f64 = 80.0;
const GESTURE_GAP_MS: u32 = 200;

impl SwipeTracker {
    /// Negative `dx` is a scroll to the left, which browsers treat as "back".
    pub fn feed(&mut self, time_ms: u32, dx: f64, dy: f64, stop: bool) -> Option<Swipe> {
        if time_ms.wrapping_sub(self.last_ms) > GESTURE_GAP_MS {
            self.reset();
        }
        self.last_ms = time_ms;
        self.x += dx;
        self.y += dy;
        let mut swipe = None;
        if !self.fired && self.x.abs() >= SWIPE_DISTANCE && self.x.abs() > 2.0 * self.y.abs() {
            self.fired = true;
            swipe = Some(if self.x < 0.0 {
                Swipe::Back
            } else {
                Swipe::Forward
            });
        }
        if stop {
            self.reset();
        }
        swipe
    }

    fn reset(&mut self) {
        self.x = 0.0;
        self.y = 0.0;
        self.fired = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tree(PathBuf);

    impl Tree {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("ferron-fm-{tag}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("music")).unwrap();
            fs::create_dir_all(root.join("src")).unwrap();
            for name in ["Makefile", "notes.txt", ".secret", "src/main.rs"] {
                fs::write(root.join(name), "").unwrap();
            }
            Self(root)
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn settle(b: &mut Browser) {
        if let Some(r) = b.take_request() {
            b.loaded(r.id, read_entries(&r.dir));
        }
    }

    fn open(dir: &Path) -> Browser {
        let mut b = Browser::new(dir.to_path_buf());
        settle(&mut b);
        b
    }

    fn names(b: &Browser) -> Vec<&str> {
        (0..b.len())
            .map(|i| b.row(i).unwrap().label.as_str())
            .collect()
    }

    #[test]
    fn lists_folders_first_and_hides_dotfiles() {
        let tree = Tree::new("list");
        let mut b = open(&tree.0);
        assert_eq!(names(&b), ["music", "src", "Makefile", "notes.txt"]);
        b.push_query(".sec");
        assert_eq!(names(&b), [".secret"]);
    }

    #[test]
    fn typing_filters_with_prefix_matches_first() {
        let tree = Tree::new("filter");
        let mut b = open(&tree.0);
        b.push_query("m");
        assert_eq!(names(&b), ["music", "Makefile"]);
        b.push_query("k");
        assert_eq!(names(&b), ["Makefile"]);
        b.clear_query();
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn back_restores_the_selection_and_forward_returns() {
        let tree = Tree::new("history");
        let mut b = open(&tree.0);
        b.move_selection(1);
        b.open_dir(b.selected_path().unwrap());
        settle(&mut b);
        assert_eq!(names(&b), ["main.rs"]);
        b.go_back();
        settle(&mut b);
        assert_eq!((b.dir.as_path(), b.selected), (tree.0.as_path(), 1));
        b.go_forward();
        settle(&mut b);
        assert_eq!(b.dir, tree.0.join("src"));
        b.go_parent();
        settle(&mut b);
        assert_eq!(b.row(b.selected).unwrap().label, "src");
    }

    #[test]
    fn a_folder_that_cannot_be_read_leaves_the_view_alone() {
        let tree = Tree::new("error");
        let mut b = open(&tree.0);
        b.open_dir(tree.0.join("missing"));
        settle(&mut b);
        assert_eq!(b.dir, tree.0);
        assert!(b.error.is_some());
        assert_eq!(b.len(), 4);
    }

    #[test]
    fn a_late_reply_is_ignored_and_typing_while_loading_is_kept() {
        let tree = Tree::new("late");
        let mut b = open(&tree.0);
        b.open_dir(tree.0.join("music"));
        let old = b.take_request().unwrap();
        assert_eq!(b.selected_path(), None);
        b.open_dir(tree.0.join("src"));
        b.push_query("ma");
        assert!(!b.loaded(old.id, read_entries(&old.dir)));
        settle(&mut b);
        assert_eq!(
            (b.dir.clone(), names(&b)),
            (tree.0.join("src"), vec!["main.rs"])
        );
    }

    #[test]
    fn shift_ctrl_and_filtering_change_what_is_selected() {
        let tree = Tree::new("marks");
        let mut b = open(&tree.0);
        let chosen = |b: &Browser| {
            (0..b.len())
                .filter(|&i| b.is_selected(i))
                .collect::<Vec<_>>()
        };
        b.extend_to(2);
        assert_eq!(chosen(&b), [0, 1, 2]);
        b.extend_to(1);
        assert_eq!(chosen(&b), [0, 1]);
        b.toggle_mark(3);
        assert_eq!(chosen(&b), [0, 1, 3]);
        b.toggle_mark(3);
        b.toggle_mark(0);
        b.toggle_mark(1);
        assert_eq!((chosen(&b), b.selection().len()), (vec![], 0));
        b.move_selection(1);
        assert_eq!(chosen(&b), [2]);
        b.select_all();
        assert_eq!(b.selection().len(), 4);
        b.push_query("m");
        assert_eq!((b.marked(), b.selection().len()), (None, 1));
    }

    #[test]
    fn names_sort_as_a_person_would() {
        let mut names = ["f10", "f2", "f02", "a", "f2b", "é1"];
        names.sort_by(|a, b| natural(a, b));
        assert_eq!(names, ["a", "f02", "f2", "f2b", "f10", "é1"]);
    }

    #[test]
    fn sorting_and_refreshing_keep_what_is_chosen() {
        let tree = Tree::new("sort");
        let mut b = open(&tree.0);
        b.toggle_mark(1);
        let chosen = b.selection();
        let names = |b: &Browser| {
            (0..b.len())
                .map(|i| b.row(i).unwrap().label.clone())
                .collect::<Vec<_>>()
        };
        let before = names(&b);
        b.sort_by(SortKey::Name);
        let mut after = b.selection();
        after.sort();
        let mut sorted = chosen.clone();
        sorted.sort();
        assert_eq!(after, sorted);
        assert_ne!(names(&b), before);
        assert!(b.refresh());
        assert!(!b.loading() && !b.refresh());
        let request = b.take_request().unwrap();
        assert!(b.is_refresh(request.id));
        assert!(!b.loaded(request.id, read_entries(&request.dir)));
        let mut again = b.selection();
        again.sort();
        assert_eq!(again, sorted);
    }

    #[test]
    fn counted_folders_sort_by_size_above_uncounted_ones() {
        let tree = Tree::new("bysize");
        for name in ["zeta", "yon", "xen"] {
            fs::create_dir(tree.0.join(name)).unwrap();
        }
        let mut b = open(&tree.0);
        let folders = |b: &Browser| {
            (0..b.len())
                .filter_map(|i| b.row(i).filter(|e| e.is_dir).map(|e| e.label.clone()))
                .collect::<Vec<_>>()
        };
        b.sort_by(SortKey::Size);
        let moved = b.set_folder_sizes([("yon".into(), 5), ("zeta".into(), 9)]);
        assert!(moved);
        assert_eq!(folders(&b)[..2], ["zeta", "yon"]);
        b.sort_by(SortKey::Size);
        assert_eq!(folders(&b)[..2], ["yon", "zeta"]);
        assert!(folders(&b)[2..].contains(&"xen".to_owned()));
    }

    #[test]
    fn typing_replaces_a_wholly_selected_name() {
        let mut f = TextField::for_name("New folder", true);
        f.whole = true;
        f.insert("ab");
        assert_eq!(f.text, "ab");
    }

    #[test]
    fn renaming_starts_before_the_extension() {
        let mut f = TextField::for_name("héllo.txt", false);
        f.backspace();
        f.insert("p");
        assert_eq!(f.text, "héllp.txt");
        assert_eq!(TextField::for_name(".bashrc", false).caret, 7);
        assert_eq!(TextField::for_name("a.b", true).caret, 3);
    }

    #[test]
    fn one_swipe_navigates_once() {
        let mut s = SwipeTracker::default();
        assert_eq!(s.feed(1000, -50.0, 2.0, false), None);
        assert_eq!(s.feed(1010, -50.0, 2.0, false), Some(Swipe::Back));
        assert_eq!(s.feed(1020, -200.0, 0.0, false), None);
        assert_eq!(s.feed(1030, 0.0, 0.0, true), None);
        assert_eq!(s.feed(1040, 90.0, 0.0, false), Some(Swipe::Forward));
    }

    #[test]
    fn a_mostly_vertical_scroll_is_not_a_swipe() {
        let mut s = SwipeTracker::default();
        assert_eq!(s.feed(1000, -90.0, 300.0, false), None);
    }
}
