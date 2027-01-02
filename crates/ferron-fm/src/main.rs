//! Ferron file manager: CPU-rendered, and it gives its frame buffers back when idle.

mod apps;
mod clipboard;
mod dnd;
mod format;
mod menu;
mod model;
mod ops;
mod paste;
mod places;
mod sizes;
mod theme;
mod undo;
mod usage;
mod view;
mod watch;

use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use ferron_ui::font::Fonts;
use ferron_ui::gfx::Canvas;
use smithay_client_toolkit::compositor::{CompositorHandler, CompositorState};
use smithay_client_toolkit::data_device_manager::DataDeviceManagerState;
use smithay_client_toolkit::data_device_manager::data_device::DataDevice;
use smithay_client_toolkit::data_device_manager::data_offer::DragOffer;
use smithay_client_toolkit::output::{OutputHandler, OutputState};
use smithay_client_toolkit::reexports::calloop::channel::{self, Sender};
use smithay_client_toolkit::reexports::calloop::generic::Generic;
use smithay_client_toolkit::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay_client_toolkit::reexports::calloop::{
    EventLoop, Interest, LoopHandle, Mode, PostAction,
};
use smithay_client_toolkit::reexports::calloop_wayland_source::WaylandSource;
use smithay_client_toolkit::registry::{ProvidesRegistryState, RegistryState};
use smithay_client_toolkit::seat::keyboard::{
    KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers,
};
use smithay_client_toolkit::seat::pointer::{PointerEvent, PointerEventKind, PointerHandler};
use smithay_client_toolkit::seat::{Capability, SeatHandler, SeatState};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shell::xdg::XdgShell;
use smithay_client_toolkit::shell::xdg::window::{
    Window, WindowConfigure, WindowDecorations, WindowHandler,
};
use smithay_client_toolkit::shm::slot::SlotPool;
use smithay_client_toolkit::shm::{Shm, ShmHandler};
use smithay_client_toolkit::{
    delegate_compositor, delegate_keyboard, delegate_output, delegate_pointer, delegate_registry,
    delegate_seat, delegate_shm, delegate_xdg_shell, delegate_xdg_window, registry_handlers,
};
use wayland_client::globals::registry_queue_init;
use wayland_client::protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

use model::{Browser, Entry, Request, SortKey, Swipe, SwipeTracker, TextField};
use theme::Palette;

/// How long after the last frame the buffers are freed.
const IDLE_RELEASE: Duration = Duration::from_secs(1);
const DOUBLE_CLICK_MS: u32 = 400;
const WHEEL_ROWS: f64 = 3.0;
const RECHECK_AFTER: Duration = Duration::from_secs(60);
/// Seconds for which a stopped "Calculate size" can be carried on.
const RESUME_COUNT: u64 = 600;
const UNDO_STEPS: usize = 30;

// Linux input button codes.
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
/// Changes in a folder are gathered for this long before it is read again.
const SETTLE: Duration = Duration::from_millis(300);
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;
const BTN_FORWARD: u32 = 0x115;
const BTN_BACK: u32 = 0x116;

/// What the worker threads send back.
enum Message {
    Loaded(u64, io::Result<Vec<Entry>>),
    Progress(u64),
    Done(Done),
    /// Bytes counted so far for a folder (`None`), or its finished size as
    /// when it was counted and whether all was readable.
    Size(PathBuf, u64, Option<(u64, bool)>),
    /// Cached sizes of the subfolders shown: path, bytes, when counted.
    Known(Vec<(PathBuf, u64, u64)>),
    /// Files and bytes a disk usage scan has counted.
    Scanning(u64, u64, u64),
    Scanned(u64, Option<(usage::Node, u64)>),
    /// Where to show it, a file, and the applications that can open it.
    Apps((i32, i32), PathBuf, Vec<apps::Application>),
    /// The file list another app sent, and the folder it was dropped on.
    Dropped(io::Result<Vec<u8>>, PathBuf),
}

struct Done {
    /// The row to select afterwards.
    select: Option<PathBuf>,
    /// Cut items that have moved, so cannot be pasted again.
    moved: Vec<PathBuf>,
    /// A folder just made, to be named.
    created: Option<PathBuf>,
    error: Option<String>,
    /// What to say when it worked.
    note: Option<String>,
    /// How to take it back.
    undo: Option<undo::Step>,
    /// Names are taken: ask before going on.
    ask: Option<paste::Transfer>,
}

impl Done {
    fn from(result: io::Result<()>) -> Self {
        Self {
            select: None,
            moved: Vec::new(),
            created: None,
            error: result.err().map(|e| e.to_string()),
            note: None,
            undo: None,
            ask: None,
        }
    }
}

/// The one file operation allowed to run at a time.
struct Running {
    label: String,
    copied: u64,
    cancel: Arc<AtomicBool>,
    inhibitor: Option<Child>,
}

struct Clip {
    paths: Vec<PathBuf>,
    cut: bool,
}

/// Keeps the session from idling while a long operation runs. logind drops the
/// hold when `cat` sees its input close, so it cannot outlive this process.
fn inhibit_idle() -> Option<Child> {
    Command::new("systemd-inhibit")
        .args([
            "--what=idle",
            "--mode=block",
            "--who=ferron-fm",
            "--why=Copying files",
            "cat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

struct App {
    registry: RegistryState,
    seats: SeatState,
    outputs: OutputState,
    shm: Shm,
    window: Window,
    loop_handle: LoopHandle<'static, App>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,

    pool: Option<SlotPool>,
    fonts: Fonts,
    width: u32,
    height: u32,
    scale: i32,
    configured: bool,
    dirty: bool,
    frame_pending: bool,
    last_draw: Instant,
    exit: bool,
    close_warned: bool,
    closing: bool,

    browser: Browser,
    modifiers: Modifiers,
    /// First row on screen, fractional while a touchpad scrolls.
    scroll: f64,
    swipe: SwipeTracker,
    last_click: Option<(usize, u32)>,

    sender: Sender<Message>,
    running: Option<Running>,
    notice: Option<(String, bool)>,
    rename: Option<(PathBuf, TextField)>,
    /// A new folder to start naming once it is listed.
    name_next: Option<PathBuf>,
    clip: Option<Clip>,
    colors: Palette,

    home: PathBuf,
    places: places::Sections,
    hits: view::Hits,
    sizes: HashMap<PathBuf, view::Size>,
    /// Stops the size calculation under way.
    sizing: Arc<AtomicBool>,
    store: sizes::Store,
    /// Cancels the background update of cached sizes.
    rechecking: Arc<AtomicBool>,
    /// The folder whose cached sizes have been asked for.
    sizes_for: Option<PathBuf>,
    /// Threads counting folders.
    workers: Vec<JoinHandle<()>>,
    history: Vec<undo::Step>,
    /// When each folder's sizes were last brought up to date.
    checked: HashMap<PathBuf, Instant>,
    usage: Option<usage::Session>,
    last_scan: u64,

    compositor: CompositorState,
    data_manager: Option<DataDeviceManagerState>,
    data_device: Option<DataDevice>,
    press: Option<dnd::Press>,
    drag: Option<dnd::Drag>,
    /// The folder a drag over the window would drop into.
    drop_hover: Option<PathBuf>,
    /// Another app's drop that is still being read.
    dropping: Option<DragOffer>,
    menu: Option<menu::Menu>,
    watcher: Option<watch::Watcher>,
    /// A refresh is waiting for the changes to settle.
    refresh_due: bool,
}

impl App {
    fn rows_on_screen(&self) -> usize {
        view::rows_on_screen(self.height as i32)
    }

    fn clamp_scroll(&mut self) {
        let max = self.browser.len().saturating_sub(self.rows_on_screen());
        self.scroll = self.scroll.clamp(0.0, max as f64);
    }

    fn reveal_selection(&mut self) {
        let selected = self.browser.selected;
        let first = self.scroll as usize;
        let rows = self.rows_on_screen().max(1);
        if selected < first {
            self.scroll = selected as f64;
        } else if selected >= first + rows {
            self.scroll = (selected + 1 - rows) as f64;
        }
        self.clamp_scroll();
    }

    /// Call after anything that changes the folder, filter or selection.
    fn changed(&mut self) {
        self.reveal_selection();
        self.dirty = true;
    }

    fn navigate(&mut self, go: impl FnOnce(&mut Browser)) {
        self.usage = None;
        self.menu = None;
        go(&mut self.browser);
        if self.browser.loading() {
            self.stop_sizing();
            self.rechecking.store(true, Ordering::Relaxed);
            self.sizes_for = None;
        }
        self.rename = None;
        self.last_click = None;
        self.dirty = true;
    }

    fn stop_sizing(&mut self) {
        self.sizing.store(true, Ordering::Relaxed);
        // A half-counted total must not look like an answer.
        self.sizes.retain(|_, size| size.done);
    }

    /// Adds up the folder on the row, replacing any calculation under way.
    fn calculate_size(&mut self, row: usize) {
        if self.browser.loading() {
            return;
        }
        let Some(entry) = self.browser.row(row).filter(|e| e.is_dir) else {
            return;
        };
        let path = self.browser.dir.join(&entry.name);
        self.stop_sizing();
        self.sizing = Arc::new(AtomicBool::new(false));
        self.sizes.insert(
            path.clone(),
            view::Size {
                bytes: 0,
                done: false,
                counted: sizes::now(),
            },
        );
        self.dirty = true;
        let (cancel, sender, store) =
            (self.sizing.clone(), self.sender.clone(), self.store.clone());
        let worker = std::thread::spawn(move || {
            let mut last = Instant::now();
            // Only recent listings are trusted: enough to carry on where an
            // interrupted count stopped.
            let since = sizes::now().saturating_sub(RESUME_COUNT);
            let old = store.load(|p| p.starts_with(&path));
            let found = sizes::walk(&path, &old, since, &cancel, &mut |bytes| {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let _ = sender.send(Message::Size(path.clone(), bytes, None));
                }
            });
            drop(old);
            if found.finished {
                send_and_save(&sender, &store, vec![path], found.records);
            } else {
                let _ = store.keep(found.records);
            }
        });
        self.keep_worker(worker);
    }

    /// Remembers a counting thread, to let it save before the program ends.
    fn keep_worker(&mut self, worker: JoinHandle<()>) {
        self.workers.retain(|w| !w.is_finished());
        self.workers.push(worker);
    }

    /// Shows the sizes already known for this folder's subfolders, then brings
    /// them up to date.
    fn show_known_sizes(&mut self) {
        self.rechecking.store(true, Ordering::Relaxed);
        self.rechecking = Arc::new(AtomicBool::new(false));
        let dir = self.browser.dir.clone();
        // Coming straight back is not worth another walk.
        let recheck = !self
            .checked
            .get(&dir)
            .is_some_and(|t| t.elapsed() < RECHECK_AFTER);
        if recheck {
            self.checked.insert(dir.clone(), Instant::now());
        }
        let (cancel, sender, store) = (
            self.rechecking.clone(),
            self.sender.clone(),
            self.store.clone(),
        );
        let worker = std::thread::spawn(move || {
            let known = store.load(|p| p.parent() == Some(&dir));
            if known.is_empty() {
                return;
            }
            let shown = known
                .iter()
                .filter(|(_, r)| r.counted > 0)
                .map(|(p, r)| (p.clone(), r.total, r.counted))
                .collect();
            let _ = sender.send(Message::Known(shown));
            if !recheck {
                return;
            }
            let roots: Vec<PathBuf> = known.into_keys().collect();
            let old = store.load(|p| roots.iter().any(|r| p.starts_with(r)));
            let mut found = sizes::Records::new();
            let (mut done, mut part) = (Vec::new(), sizes::Records::new());
            for root in roots {
                let walked = sizes::walk(&root, &old, 0, &cancel, &mut |_| {});
                if !walked.finished {
                    part = walked.records;
                    break;
                }
                found.extend(walked.records);
                done.push(root);
            }
            drop(old);
            if !done.is_empty() {
                send_and_save(&sender, &store, done, found);
            }
            let _ = store.keep(part);
        });
        self.keep_worker(worker);
    }

    fn open_usage(&mut self) {
        self.rename = None;
        self.stop_sizing();
        self.last_scan += 1;
        let session = usage::Session::new(self.last_scan, self.browser.dir.clone());
        let (id, dir, cancel) = (session.id, session.dir.clone(), session.cancel.clone());
        self.usage = Some(session);
        self.dirty = true;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let mut last = Instant::now();
            let tree = usage::scan(&dir, &cancel, &mut |files, bytes| {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let _ = sender.send(Message::Scanning(id, files, bytes));
                }
            });
            let _ = sender.send(Message::Scanned(id, tree));
        });
    }

    fn close_usage(&mut self) {
        self.usage = None;
        self.dirty = true;
    }

    /// Keeps the selected row of the tree on screen.
    fn reveal_in_usage(&mut self) {
        let rows = self.rows_on_screen().max(1);
        let Some(session) = &mut self.usage else {
            return;
        };
        let count = session.rows().len();
        session.selected = session.selected.min(count.saturating_sub(1));
        let first = session.scroll as usize;
        if session.selected < first {
            session.scroll = session.selected as f64;
        } else if session.selected >= first + rows {
            session.scroll = (session.selected + 1 - rows) as f64;
        }
        session.scroll = session.scroll.min(count.saturating_sub(rows) as f64);
        self.dirty = true;
    }

    /// Leaves the tree for the folder holding the selected row.
    fn show_in_folder(&mut self) {
        let Some((dir, name)) = self.usage.as_mut().and_then(usage::Session::location) else {
            return;
        };
        self.navigate(|b| b.open_dir_selecting(dir, name));
    }

    fn usage_key(&mut self, sym: Keysym) {
        let Modifiers { ctrl, alt, .. } = self.modifiers;
        let page = self.rows_on_screen().max(1) as isize;
        let Some(session) = &mut self.usage else {
            return;
        };
        let mut by = 0_isize;
        match sym {
            Keysym::q | Keysym::w if ctrl => return self.close(),
            Keysym::u if ctrl => return self.close_usage(),
            Keysym::Escape | Keysym::BackSpace | Keysym::XF86_Back => return self.close_usage(),
            Keysym::Left if alt => return self.close_usage(),
            Keysym::F5 => return self.open_usage(),
            Keysym::Return | Keysym::KP_Enter => return self.show_in_folder(),
            Keysym::Left => session.collapse(),
            Keysym::Right => session.expand(),
            Keysym::space => session.toggle(session.selected),
            Keysym::Up => by = -1,
            Keysym::Down => by = 1,
            Keysym::Page_Up => by = -page,
            Keysym::Page_Down => by = page,
            Keysym::Home => by = isize::MIN,
            Keysym::End => by = isize::MAX,
            _ => return,
        }
        session.selected = session.selected.saturating_add_signed(by);
        self.reveal_in_usage();
    }

    fn click(&mut self, x: i32, y: i32, time: u32, serial: u32) {
        self.press = None;
        let hit = self.hits.at(x * self.scale, y * self.scale).cloned();
        if self.menu.is_some() {
            match hit {
                Some(view::Hit::MenuItem(index)) => self.choose(index),
                Some(view::Hit::MenuBody) => {}
                // A click elsewhere only closes the menu.
                _ => {
                    self.menu = None;
                    self.dirty = true;
                }
            }
            return;
        }
        let Some(hit) = hit else { return };
        match hit {
            view::Hit::Sort(key) => self.sort_by(key),
            view::Hit::MenuBody | view::Hit::MenuItem(_) => {}
            view::Hit::Usage => {
                if self.usage.is_some() {
                    self.close_usage();
                } else {
                    self.open_usage();
                }
            }
            view::Hit::Row(row) if self.usage.is_some() => {
                if let Some(session) = &mut self.usage {
                    session.selected = row;
                    session.toggle(row);
                }
                self.reveal_in_usage();
            }
            view::Hit::Back if self.usage.is_some() => self.close_usage(),
            view::Hit::Back => self.navigate(Browser::go_back),
            view::Hit::Forward => self.navigate(Browser::go_forward),
            view::Hit::Up => self.navigate(Browser::go_parent),
            view::Hit::Folder(dir) => self.navigate(|b| b.open_dir(dir)),
            view::Hit::Size(row) => {
                self.browser.select(row);
                self.last_click = None;
                self.calculate_size(row);
            }
            view::Hit::Row(row) if self.modifiers.ctrl || self.modifiers.shift => {
                if self.modifiers.ctrl {
                    self.browser.toggle_mark(row);
                } else {
                    self.browser.extend_to(row);
                }
                self.last_click = None;
                self.dirty = true;
            }
            view::Hit::Row(row) if row < self.browser.len() => {
                let double = self
                    .last_click
                    .is_some_and(|(r, t)| r == row && time.wrapping_sub(t) <= DOUBLE_CLICK_MS);
                let collapse =
                    !double && self.browser.marked().is_some() && self.browser.is_selected(row);
                if !collapse {
                    self.browser.select(row);
                }
                self.last_click = Some((row, time));
                self.dirty = true;
                if double {
                    self.activate();
                } else {
                    let at = (f64::from(x), f64::from(y));
                    self.press = Some(dnd::Press {
                        at,
                        serial,
                        row,
                        collapse,
                    });
                }
            }
            view::Hit::Row(_) => {}
        }
    }

    /// Lets sorting by size see counted folders.
    fn resize(&mut self, sizes: Vec<(PathBuf, u64)>) {
        let names = sizes
            .into_iter()
            .filter_map(|(p, bytes)| Some((p.file_name()?.to_owned(), bytes)));
        if self.browser.set_folder_sizes(names) {
            // Rows moved under the pointer.
            self.press = None;
            self.last_click = None;
            self.reveal_selection();
        }
    }

    /// Re-reads the folder once a burst of changes is over.
    fn folder_changed(&mut self) {
        if !self.watcher.as_ref().is_some_and(watch::Watcher::changed) || self.refresh_due {
            return;
        }
        let timer = Timer::from_duration(SETTLE);
        self.refresh_due = self
            .loop_handle
            .insert_source(timer, |_, _, app: &mut App| {
                if app.browser.refresh() {
                    app.refresh_due = false;
                    TimeoutAction::Drop
                } else {
                    TimeoutAction::ToDuration(SETTLE)
                }
            })
            .is_ok();
    }

    fn sort_by(&mut self, key: SortKey) {
        self.rename = None;
        self.last_click = None;
        self.browser.sort_by(key);
        self.changed();
    }

    /// Reads a folder on its own thread, so a hung drive blocks nothing else.
    fn read(&self, request: Request) {
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let result = model::read_entries(&request.dir);
            let _ = sender.send(Message::Loaded(request.id, result));
        });
    }

    fn message(&mut self, message: Message) {
        match message {
            Message::Loaded(id, result) => {
                let quiet = self.browser.is_refresh(id);
                let before = self.menu.is_some().then(|| self.browser.selection());
                let changed = self.browser.loaded(id, result);
                if let Some(watcher) = &mut self.watcher {
                    watcher.watch(&self.browser.dir);
                }
                // A menu must not act on other files than it was opened on. A
                // question about a paste does not depend on the selection.
                let asking = self.menu.as_ref().is_some_and(menu::Menu::is_question);
                if changed || !asking && before.is_some_and(|b| b != self.browser.selection()) {
                    self.menu = None;
                }
                if changed {
                    self.scroll = 0.0;
                    self.rename = None;
                    self.sizes.clear();
                    self.window
                        .set_title(self.browser.dir.display().to_string());
                }
                if quiet {
                    // Stay where the user has scrolled to; rows may have moved.
                    self.press = None;
                    let renaming = self.rename.as_ref().map(|(p, _)| p);
                    if renaming.is_some() && renaming != self.browser.selected_path().as_ref() {
                        self.rename = None;
                    }
                    self.clamp_scroll();
                    self.dirty = true;
                    return;
                }
                self.changed();
                if self.sizes_for.as_ref() != Some(&self.browser.dir) && !self.browser.loading() {
                    self.sizes_for = Some(self.browser.dir.clone());
                    self.show_known_sizes();
                }
                if self.name_next.is_some() && self.name_next == self.browser.selected_path() {
                    self.name_next = None;
                    self.start_rename();
                    if let Some((_, field)) = &mut self.rename {
                        field.whole = true;
                    }
                }
            }
            Message::Apps(at, file, apps) => self.show_apps(at, file, apps),
            Message::Dropped(list, into) => self.dropped(list, into),
            Message::Progress(bytes) => {
                if let Some(running) = &mut self.running {
                    running.copied = bytes;
                    self.dirty = true;
                }
            }
            Message::Done(result) => self.finished(result),
            Message::Scanning(id, files, bytes) => {
                if let Some(session) = self.usage.as_mut().filter(|s| s.id == id) {
                    session.counted = (files, bytes);
                    self.dirty = true;
                }
            }
            Message::Scanned(id, tree) => {
                // A reply for a view that was closed is dropped here.
                let Some(session) = self.usage.as_mut().filter(|s| s.id == id) else {
                    return;
                };
                match tree {
                    Some((root, unreadable)) => {
                        session.root = Some(root);
                        session.unreadable = unreadable;
                        self.dirty = true;
                    }
                    None => {
                        self.notice = Some(("That folder could not be scanned".into(), true));
                        self.close_usage();
                    }
                }
            }
            Message::Size(path, bytes, done) => {
                // Late replies for a cancelled folder find no entry.
                let Some(size) = self.sizes.get_mut(&path) else {
                    return;
                };
                let asked = !size.done;
                size.bytes = bytes;
                self.dirty = true;
                if let Some((counted, complete)) = done {
                    (size.done, size.counted) = (true, counted);
                    if asked && !complete {
                        self.notice = Some((
                            "Some files could not be read; the size is a minimum".into(),
                            true,
                        ));
                    }
                    self.resize(vec![(path, bytes)]);
                }
            }
            Message::Known(known) => {
                let here = |p: &Path| p.parent() == Some(self.browser.dir.as_path());
                let known: Vec<_> = known.into_iter().filter(|(p, ..)| here(p)).collect();
                for (path, bytes, counted) in &known {
                    // One being counted right now is newer.
                    let size = view::Size {
                        bytes: *bytes,
                        done: true,
                        counted: *counted,
                    };
                    self.sizes.entry(path.clone()).or_insert(size);
                }
                self.dirty = true;
                self.resize(known.into_iter().map(|(p, bytes, _)| (p, bytes)).collect());
            }
        }
    }

    /// Runs a file operation away from the UI thread.
    fn start(
        &mut self,
        label: String,
        inhibit: bool,
        work: impl FnOnce(&AtomicBool, &mut dyn FnMut(u64)) -> Done + Send + 'static,
    ) {
        if self.running.is_some() {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let inhibitor = inhibit.then(inhibit_idle).flatten();
        self.close_warned = false;
        self.running = Some(Running {
            label,
            copied: 0,
            cancel: cancel.clone(),
            inhibitor,
        });
        self.notice = None;
        self.dirty = true;
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let mut last = Instant::now();
            let mut progress = |bytes| {
                if last.elapsed() >= Duration::from_millis(200) {
                    last = Instant::now();
                    let _ = sender.send(Message::Progress(bytes));
                }
            };
            let done = work(&cancel, &mut progress);
            let _ = sender.send(Message::Done(done));
        });
    }

    fn finished(&mut self, done: Done) {
        if let Some(mut child) = self.running.take().and_then(|r| r.inhibitor) {
            drop(child.stdin.take());
            let _ = child.wait();
        }
        if let Some(clip) = &mut self.clip {
            clip.paths.retain(|p| !done.moved.contains(p));
            if clip.paths.is_empty() {
                self.clip = None;
                // Their old paths would fail if pasted again.
                if !done.moved.is_empty() {
                    std::thread::spawn(clipboard::clear);
                }
            }
        }
        if let Some(step) = done.undo {
            self.history.push(step);
            if self.history.len() > UNDO_STEPS {
                self.history.remove(0);
            }
        }
        if let Some(error) = done.error {
            self.notice = Some((error, true));
        } else if let Some(note) = done.note {
            self.notice = Some((note, false));
        }
        let dir = self.browser.dir.clone();
        let here = |p: &PathBuf| p.parent() == Some(dir.as_path());
        self.name_next = done.created.filter(here);
        if self.name_next.is_some() {
            // A filter would hide the new folder.
            self.browser.clear_query();
        }
        let select = done.select.filter(here);
        self.stop_sizing();
        self.sizes.clear();
        // Files were changed here: look again.
        self.sizes_for = None;
        self.checked.clear();
        self.browser
            .reload(select.and_then(|p| p.file_name().map(ToOwned::to_owned)));
        self.dirty = true;
        // Closing was waiting for this.
        self.exit |= self.closing;
        if let Some(transfer) = done.ask.filter(|_| !self.closing) {
            self.ask_about_clash(transfer);
        }
    }

    fn close(&mut self) {
        match &self.running {
            None => self.exit = true,
            // The first request warns; the second cancels and leaves once the
            // partial copy has been cleaned up.
            Some(running) if self.close_warned => {
                running.cancel.store(true, Ordering::Relaxed);
                self.closing = true;
            }
            Some(_) => {
                self.close_warned = true;
                self.notice = Some((
                    "Still working. Close again to cancel and quit.".into(),
                    true,
                ));
                self.dirty = true;
            }
        }
    }

    fn take_clip(&mut self, cut: bool) {
        let paths = self.browser.selection();
        if paths.is_empty() {
            return;
        }
        let verb = if cut { "move" } else { "copy" };
        self.notice = Some((format!("Ctrl+V to {verb} {}", describe(&paths)), false));
        let shared = paths.clone();
        // If this fails, pasting within this window still works.
        std::thread::spawn(move || clipboard::write(&shared));
        self.clip = Some(Clip { paths, cut });
        self.dirty = true;
    }

    fn paste(&mut self) {
        if self.browser.loading() {
            return;
        }
        let own = self.clip.as_ref().map(|c| (c.paths.clone(), c.cut));
        let into = self.browser.dir.clone();
        self.start("Pasting".into(), true, move |cancel, progress| {
            let (paths, moving) = match clipboard::read() {
                Ok(clipboard::Content::Files(paths)) => {
                    // The clipboard does not say whether they were cut.
                    let cut = own.is_some_and(|(mine, cut)| cut && mine == paths);
                    (paths, cut)
                }
                Ok(clipboard::Content::Image(mime)) => {
                    return match clipboard::save_image(&into, &mime) {
                        Ok(path) => Done {
                            undo: Some(undo::Step::Added(vec![path.clone()])),
                            select: Some(path),
                            ..Done::from(Ok(()))
                        },
                        Err(e) => Done::from(Err(e)),
                    };
                }
                Ok(clipboard::Content::Nothing) => {
                    return Done::from(Err(io::Error::other("No files or image to paste")));
                }
                // Without `wl-paste`, only what was copied here.
                Err(e) => match own {
                    Some(own) => own,
                    None => return Done::from(Err(e)),
                },
            };
            paste::Transfer {
                paths,
                into,
                moving,
                announce: false,
            }
            .run(None, cancel, progress)
        });
    }

    fn trash(&mut self) {
        let paths = self.browser.selection();
        if paths.is_empty() {
            return;
        }
        let label = format!("Trashing {}", describe(&paths));
        self.start(label, false, move |_, _| {
            let mut done = Done::from(ops::trash(&paths));
            // Some may have gone even if others failed.
            let gone: Vec<PathBuf> = paths
                .into_iter()
                .filter(|p| p.symlink_metadata().is_err())
                .collect();
            done.undo = (!gone.is_empty()).then_some(undo::Step::Trashed(gone));
            done
        });
    }

    fn in_trash(&self) -> bool {
        self.browser.dir == undo::trash_folder(&self.home)
    }

    fn restore(&mut self) {
        let items = self.browser.selection();
        if items.is_empty() || !self.in_trash() {
            return;
        }
        let label = format!("Restoring {}", describe(&items));
        self.start(label, false, move |_, _| {
            let (restored, result) = undo::restore(&items);
            let mut done = Done::from(result);
            if done.error.is_none() {
                done.note = Some(format!("Restored {}", describe(&items)));
            }
            done.undo = (!restored.is_empty()).then_some(undo::Step::Restored(restored));
            done
        });
    }

    fn undo(&mut self) {
        if self.running.is_some() {
            return;
        }
        let Some(step) = self.history.pop() else {
            self.notice = Some(("Nothing to undo".into(), false));
            self.dirty = true;
            return;
        };
        self.start("Undoing".into(), true, move |cancel, _| {
            let mut done = Done::from(undo::run(step, cancel));
            if done.error.is_none() {
                done.note = Some("Undone".into());
            }
            done
        });
    }

    fn new_folder(&mut self) {
        self.create("Making a folder", ops::new_folder);
    }

    fn new_file(&mut self) {
        self.create("Making a file", ops::new_file);
    }

    /// Makes something new here and starts naming it.
    fn create(&mut self, label: &str, make: fn(&Path) -> io::Result<PathBuf>) {
        if self.browser.loading() {
            return;
        }
        let dir = self.browser.dir.clone();
        self.start(label.into(), false, move |_, _| match make(&dir) {
            Ok(path) => Done {
                undo: Some(undo::Step::Added(vec![path.clone()])),
                select: Some(path.clone()),
                created: Some(path),
                ..Done::from(Ok(()))
            },
            Err(e) => Done::from(Err(e)),
        });
    }

    fn start_rename(&mut self) {
        if self.browser.marked().is_some_and(|n| n > 1) {
            self.notice = Some(("Rename works on one item at a time".into(), true));
            self.dirty = true;
            return;
        }
        let Some(path) = self.browser.selected_path() else {
            return;
        };
        let Some(entry) = self.browser.row(self.browser.selected) else {
            return;
        };
        if self.running.is_none() {
            self.rename = Some((path, TextField::for_name(&entry.label, entry.is_dir)));
            self.notice = None;
            self.changed();
        }
    }

    fn commit_rename(&mut self) {
        let Some((path, field)) = self.rename.take() else {
            return;
        };
        self.dirty = true;
        // Unchanged, including a name that is not valid UTF-8.
        if path
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == field.text)
        {
            return;
        }
        self.start("Renaming".into(), false, move |_, _| {
            match ops::rename(&path, &field.text) {
                Ok(to) => Done {
                    undo: Some(undo::Step::Moved(vec![(path, to.clone())])),
                    select: Some(to),
                    ..Done::from(Ok(()))
                },
                Err(e) => Done::from(Err(e)),
            }
        });
    }

    fn rename_key(&mut self, event: &KeyEvent, repeat: bool) {
        let Modifiers { ctrl, alt, .. } = self.modifiers;
        let Some((_, field)) = &mut self.rename else {
            return;
        };
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter if !repeat => return self.commit_rename(),
            Keysym::Escape => self.rename = None,
            Keysym::BackSpace => field.backspace(),
            Keysym::Delete => field.delete(),
            Keysym::Left => field.left(),
            Keysym::Right => field.right(),
            Keysym::Home => field.home(),
            Keysym::End => field.end(),
            _ if ctrl || alt => {}
            _ => field.insert(event.utf8.as_deref().unwrap_or_default()),
        }
        self.dirty = true;
    }

    /// The menu for the selected row, opened from the keyboard.
    fn key_menu(&mut self) {
        let row = self.browser.selected;
        let line = row.saturating_sub(self.scroll as usize) as i32;
        let x = (view::list_left(self.width as i32) + 60) * self.scale;
        let y = view::row_bottom(line) * self.scale;
        let row = (row < self.browser.len()).then_some(row);
        self.open_menu(x, y, row);
    }

    fn activate(&mut self) {
        let Some(path) = self.browser.selected_path() else {
            return;
        };
        if self
            .browser
            .row(self.browser.selected)
            .is_some_and(|e| e.is_dir)
        {
            self.navigate(|b| b.open_dir(path));
        } else {
            open_external(path);
        }
    }

    fn key(&mut self, event: &KeyEvent, repeat: bool) {
        let Modifiers {
            ctrl, alt, logo, ..
        } = self.modifiers;
        if logo {
            return;
        }
        if self.rename.is_some() {
            return self.rename_key(event, repeat);
        }
        let page = self.rows_on_screen().max(1) as isize;
        let shift = self.modifiers.shift;
        // Shortcuts must work with Caps Lock or Shift held.
        let sym = match event.keysym.raw() {
            upper @ 0x41..=0x5a => Keysym::new(upper + 0x20),
            _ => event.keysym,
        };
        if self.menu.is_some() && self.menu_key(sym) {
            return;
        }
        if self.usage.is_some() {
            return self.usage_key(sym);
        }
        match sym {
            Keysym::Menu => return self.key_menu(),
            Keysym::F10 if shift => return self.key_menu(),
            Keysym::u if ctrl => return self.open_usage(),
            Keysym::n if ctrl && shift => return self.new_folder(),
            Keysym::n if ctrl && alt => return self.new_file(),
            Keysym::a if ctrl => self.browser.select_all(),
            Keysym::z if ctrl && !repeat => return self.undo(),
            Keysym::Left if alt => return self.navigate(Browser::go_back),
            Keysym::Right if alt => return self.navigate(Browser::go_forward),
            Keysym::Up if alt => return self.navigate(Browser::go_parent),
            Keysym::XF86_Back => return self.navigate(Browser::go_back),
            Keysym::XF86_Forward => return self.navigate(Browser::go_forward),
            Keysym::Return | Keysym::KP_Enter if !repeat => return self.activate(),
            Keysym::q | Keysym::w if ctrl => return self.close(),
            Keysym::c if ctrl => return self.take_clip(false),
            Keysym::x if ctrl => return self.take_clip(true),
            // Not on repeat: a held key must not act on file after file.
            Keysym::v if ctrl && !repeat => return self.paste(),
            Keysym::Delete if !repeat && !ctrl && !alt && self.in_trash() => {
                self.notice = Some((
                    "Already in the Trash. Right-click to restore.".into(),
                    false,
                ));
            }
            Keysym::Delete if !repeat && !ctrl && !alt => return self.trash(),
            Keysym::F2 => return self.start_rename(),
            Keysym::space if ctrl => return self.calculate_size(self.browser.selected),
            Keysym::h if ctrl => self.browser.toggle_hidden(),
            Keysym::F5 => self.browser.reload(None),
            Keysym::Escape if self.browser.query.is_empty() => {
                if let Some(running) = &self.running {
                    running.cancel.store(true, Ordering::Relaxed);
                }
                self.notice = None;
                self.stop_sizing();
                self.browser.clear_marks();
            }
            Keysym::Escape => {
                if !self.browser.clear_marks() {
                    self.browser.clear_query();
                }
            }
            Keysym::BackSpace if ctrl => self.browser.clear_query(),
            // A held Backspace stops at an empty filter rather than going back.
            Keysym::BackSpace if self.browser.query.is_empty() => {
                if !repeat {
                    self.navigate(Browser::go_back);
                }
                return;
            }
            Keysym::BackSpace => self.browser.pop_query(),
            Keysym::Up
            | Keysym::Down
            | Keysym::Page_Up
            | Keysym::Page_Down
            | Keysym::Home
            | Keysym::End => {
                let by = match sym {
                    Keysym::Up => -1,
                    Keysym::Down => 1,
                    Keysym::Page_Up => -page,
                    Keysym::Page_Down => page,
                    Keysym::Home => isize::MIN,
                    _ => isize::MAX,
                };
                if shift {
                    self.browser
                        .extend_to(self.browser.selected.saturating_add_signed(by));
                } else {
                    self.browser.move_selection(by);
                }
            }
            _ => {
                let Some(text) = event.utf8.as_deref() else {
                    return;
                };
                if ctrl || alt || text.chars().all(char::is_control) {
                    return;
                }
                self.browser.push_query(text);
            }
        }
        self.changed();
    }

    fn pointer_event(&mut self, event: &PointerEvent, qh: &QueueHandle<Self>) {
        match event.kind {
            PointerEventKind::Motion { .. } if self.menu.is_some() => {
                let (x, y) = (event.position.0 as i32, event.position.1 as i32);
                let hover = match self.hits.at(x * self.scale, y * self.scale) {
                    Some(view::Hit::MenuItem(index)) => Some(*index),
                    _ => None,
                };
                if let Some(menu) = self.menu.as_mut().filter(|m| m.hover != hover) {
                    menu.hover = hover;
                    self.dirty = true;
                }
            }
            PointerEventKind::Motion { .. } => {
                self.drag_motion(event.position.0, event.position.1, qh)
            }
            PointerEventKind::Release {
                button: BTN_LEFT, ..
            } => {
                if let Some(press) = self.press.take()
                    && press.collapse
                {
                    self.browser.select(press.row);
                    self.dirty = true;
                }
            }
            PointerEventKind::Leave { .. } => self.press = None,
            PointerEventKind::Press {
                button,
                time,
                serial,
            } => match button {
                _ if self.rename.take().is_some() => self.dirty = true,
                BTN_SIDE | BTN_BACK if self.usage.is_some() => self.close_usage(),
                BTN_SIDE | BTN_BACK => self.navigate(Browser::go_back),
                BTN_EXTRA | BTN_FORWARD => self.navigate(Browser::go_forward),
                BTN_RIGHT => {
                    let (x, y) = (
                        event.position.0 as i32 * self.scale,
                        event.position.1 as i32 * self.scale,
                    );
                    let hit = self.hits.at(x, y).cloned();
                    let reopen = self.menu.take().is_some();
                    self.dirty |= reopen;
                    match hit {
                        Some(view::Hit::Row(row) | view::Hit::Size(row)) => {
                            self.open_menu(x, y, Some(row))
                        }
                        // The header and sidebar have no menu.
                        None if view::in_list(
                            event.position.0 as i32,
                            event.position.1 as i32,
                            self.width as i32,
                            self.height as i32,
                        ) =>
                        {
                            self.open_menu(x, y, None);
                        }
                        _ => {}
                    }
                }
                BTN_LEFT => self.click(
                    event.position.0 as i32,
                    event.position.1 as i32,
                    time,
                    serial,
                ),
                _ => {}
            },
            PointerEventKind::Axis {
                time,
                horizontal,
                vertical,
                source,
            } => {
                self.dirty |= self.menu.take().is_some();
                use wl_pointer::AxisSource;
                let touch = matches!(source, Some(AxisSource::Finger | AxisSource::Continuous));
                // The stop frame carries no source on some compositors.
                if touch || horizontal.stop || vertical.stop {
                    let stop = horizontal.stop || vertical.stop;
                    match self
                        .swipe
                        .feed(time, horizontal.absolute, vertical.absolute, stop)
                    {
                        Some(Swipe::Back) if self.usage.is_some() => return self.close_usage(),
                        Some(Swipe::Back) => return self.navigate(Browser::go_back),
                        Some(Swipe::Forward) => return self.navigate(Browser::go_forward),
                        None => {}
                    }
                }
                let rows = if vertical.value120 != 0 {
                    f64::from(vertical.value120) / 120.0 * WHEEL_ROWS
                } else if vertical.discrete != 0 {
                    f64::from(vertical.discrete) * WHEEL_ROWS
                } else {
                    vertical.absolute / f64::from(view::ROW)
                };
                let screen = self.rows_on_screen();
                if let Some(session) = self.usage.as_mut().filter(|_| rows != 0.0) {
                    let max = session.rows().len().saturating_sub(screen) as f64;
                    let before = session.scroll as usize;
                    session.scroll = (session.scroll + rows).clamp(0.0, max);
                    self.dirty |= session.scroll as usize != before;
                } else if rows != 0.0 {
                    let before = self.scroll as usize;
                    self.scroll += rows;
                    self.clamp_scroll();
                    // Redraw only when a different row reaches the top.
                    self.dirty |= self.scroll as usize != before;
                }
            }
            _ => {}
        }
    }

    fn draw(&mut self, qh: &QueueHandle<Self>) {
        let (w, h) = (
            self.width as i32 * self.scale,
            self.height as i32 * self.scale,
        );
        let need = (w * h * 4) as usize;
        if self.pool.is_none() {
            self.pool = SlotPool::new(need, &self.shm).ok();
        }
        let Some(pool) = self.pool.as_mut() else {
            return;
        };
        let Ok((buffer, bytes)) = pool.create_buffer(w, h, w * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        // SAFETY: the slot is page-aligned and only this function writes to it.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<u32>(), bytes.len() / 4)
        };
        let mut canvas = Canvas::new(pixels, w, h);
        let working = self.running.as_ref().map(|r| match r.copied {
            0 => format!("{}…  (Esc cancels)", r.label),
            n => format!("{}…  {} MB  (Esc cancels)", r.label, n >> 20),
        });
        // A warning outranks progress; otherwise progress outranks old notices.
        let notice = match (&self.notice, &working) {
            (Some((text, true)), _) => Some((text.as_str(), true)),
            (_, Some(text)) => Some((text.as_str(), false)),
            (Some((text, error)), None) => Some((text.as_str(), *error)),
            (None, None) => None,
        };
        let over = view::Overlay {
            rename: self.rename.as_ref().map(|(_, f)| f),
            notice,
            sizes: &self.sizes,
            places: &self.places,
            home: &self.home,
            usage: self.usage.as_ref(),
        };
        let first = self.scroll as usize;
        let scale = self.scale;
        self.hits = view::draw(
            &mut canvas,
            &mut self.fonts,
            &self.browser,
            &over,
            &self.colors,
            first,
            scale,
        );

        if let Some(target) = &self.drop_hover {
            let browser = &self.browser;
            let is_target = |hit: &view::Hit| match hit {
                view::Hit::Folder(dir) => dir == target,
                view::Hit::Row(row) => browser
                    .row(*row)
                    .is_some_and(|e| e.is_dir && browser.dir.join(&e.name) == *target),
                _ => false,
            };
            for (rect, _) in self.hits.areas().filter(|(_, hit)| is_target(hit)) {
                canvas.stroke_rounded_rect(
                    *rect,
                    (6 * scale) as f32,
                    (2 * scale) as f32,
                    self.colors.folder,
                );
            }
        }

        if let Some(menu) = &self.menu {
            menu.draw(
                &mut canvas,
                &mut self.fonts,
                &self.colors,
                scale,
                &mut self.hits,
            );
        }

        let surface = self.window.wl_surface();
        surface.set_buffer_scale(self.scale);
        if buffer.attach_to(surface).is_err() {
            return;
        }
        surface.damage_buffer(0, 0, w, h);
        surface.frame(qh, surface.clone());
        self.window.commit();

        self.dirty = false;
        self.frame_pending = true;
        self.last_draw = Instant::now();
    }

    /// Unmaps the frame buffers. The compositor keeps showing the last frame
    /// from its own mapping, and the toolkit destroys a buffer still in use
    /// only once the compositor releases it.
    fn release_buffers(&mut self) {
        self.pool = None;
        // SAFETY: only returns free heap pages to the kernel.
        unsafe { libc::malloc_trim(0) };
    }
}

/// Reports the finished size of each of `roots`, then caches all of it.
fn send_and_save(
    sender: &Sender<Message>,
    store: &sizes::Store,
    roots: Vec<PathBuf>,
    found: sizes::Records,
) {
    for root in &roots {
        if let Some(r) = found.get(root) {
            let _ = sender.send(Message::Size(
                root.clone(),
                r.total,
                Some((r.counted, r.complete)),
            ));
        }
    }
    // Not being able to cache only costs a recount later.
    let _ = store.save(&roots, found);
    // SAFETY: only returns free heap pages to the kernel.
    unsafe { libc::malloc_trim(0) };
}

fn on_mains() -> bool {
    let Ok(supplies) = std::fs::read_dir("/sys/class/power_supply") else {
        return true;
    };
    let mains: Vec<bool> = supplies
        .flatten()
        .filter(|s| {
            std::fs::read_to_string(s.path().join("type")).is_ok_and(|t| t.trim() == "Mains")
        })
        .map(|s| std::fs::read_to_string(s.path().join("online")).is_ok_and(|o| o.trim() == "1"))
        .collect();
    // A desktop may list no supply at all.
    mains.is_empty() || mains.contains(&true)
}

/// Run by the idle manager: counts the cached folders again, without a window
/// and out of everything else's way.
fn recount(home: &Path) -> io::Result<()> {
    if !on_mains() {
        return Ok(());
    }
    // SAFETY: plain system calls on this process; failing only leaves the
    // priority as it was.
    unsafe {
        libc::setpriority(libc::PRIO_PROCESS, 0, 19);
        // ioprio_set(IOPRIO_WHO_PROCESS, this one, the idle class).
        libc::syscall(libc::SYS_ioprio_set, 1, 0, 3 << 13);
    }
    // Asked to stop, it saves what it has listed and then leaves.
    // SAFETY: the handler only stores to an atomic.
    unsafe {
        let handler = stop as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::signal(libc::SIGTERM, handler);
        libc::signal(libc::SIGINT, handler);
    }
    sizes::Store::new(home).recount(&STOP)
}

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

/// `notes.txt`, or `3 items`.
fn describe(paths: &[PathBuf]) -> String {
    match paths {
        [one] => one
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned(),
        _ => format!("{} items", paths.len()),
    }
}

fn open_external(path: PathBuf) {
    let child = Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match child {
        // Reap it, or each opened file leaves a zombie behind.
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
        }
        Err(e) => eprintln!("ferron-fm: cannot run xdg-open: {e}"),
    }
}

impl CompositorHandler for App {
    fn scale_factor_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        surface: &wl_surface::WlSurface,
        factor: i32,
    ) {
        if surface != self.window.wl_surface() {
            return;
        }
        self.scale = factor.max(1);
        self.release_buffers();
        self.dirty = true;
    }

    fn transform_changed(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: wl_output::Transform,
    ) {
    }

    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {
        self.frame_pending = false;
    }

    fn surface_enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }

    fn surface_leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_surface::WlSurface,
        _: &wl_output::WlOutput,
    ) {
    }
}

impl WindowHandler for App {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.close();
    }

    fn configure(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &Window,
        configure: WindowConfigure,
        _: u32,
    ) {
        let width = configure.new_size.0.map_or(900, |v| v.get());
        let height = configure.new_size.1.map_or(600, |v| v.get());
        if (width, height) != (self.width, self.height) {
            self.width = width;
            self.height = height;
            self.release_buffers();
        }
        self.configured = true;
        // A new size must not be held back by a callback for the old one.
        self.frame_pending = false;
        self.clamp_scroll();
        self.dirty = true;
    }
}

impl SeatHandler for App {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }

    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}

    fn new_capability(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        seat: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self
                .seats
                .get_keyboard_with_repeat(
                    qh,
                    &seat,
                    None,
                    self.loop_handle.clone(),
                    Box::new(|app: &mut App, _, event| app.key(&event, true)),
                )
                .ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
            self.data_device = self
                .data_manager
                .as_ref()
                .map(|m| m.get_data_device(qh, &seat));
        }
    }

    fn remove_capability(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: wl_seat::WlSeat,
        capability: Capability,
    ) {
        if capability == Capability::Keyboard
            && let Some(keyboard) = self.keyboard.take()
        {
            keyboard.release();
        }
        if capability == Capability::Pointer
            && let Some(pointer) = self.pointer.take()
        {
            pointer.release();
        }
    }

    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
        _: &[u32],
        _: &[Keysym],
    ) {
        // Pick up a theme changed while the window was in the background.
        self.places = places::load(&self.home);
        self.dirty = true;
        let colors = Palette::load();
        if colors != self.colors {
            self.colors = colors;
            self.dirty = true;
        }
    }

    fn leave(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: &wl_surface::WlSurface,
        _: u32,
    ) {
    }

    fn press_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(&event, false);
    }

    fn repeat_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        event: KeyEvent,
    ) {
        self.key(&event, true);
    }

    fn release_key(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        _: KeyEvent,
    ) {
    }

    fn update_modifiers(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &wl_keyboard::WlKeyboard,
        _: u32,
        modifiers: Modifiers,
        _: RawModifiers,
        _: u32,
    ) {
        self.modifiers = modifiers;
    }
}

impl PointerHandler for App {
    fn pointer_frame(
        &mut self,
        _: &Connection,
        qh: &QueueHandle<Self>,
        _: &wl_pointer::WlPointer,
        events: &[PointerEvent],
    ) {
        // The drag icon is a surface of ours too.
        for event in events {
            if &event.surface == self.window.wl_surface() {
                self.pointer_event(event, qh);
            }
        }
    }
}

impl OutputHandler for App {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for App {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for App {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_compositor!(App);
delegate_output!(App);
delegate_shm!(App);
delegate_seat!(App);
delegate_keyboard!(App);
delegate_pointer!(App);
delegate_xdg_shell!(App);
delegate_xdg_window!(App);
delegate_registry!(App);

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let home = std::env::var_os("HOME").map_or_else(|| PathBuf::from("/"), PathBuf::from);
    if std::env::args_os().nth(1).is_some_and(|a| a == "--recount") {
        return Ok(recount(&home)?);
    }
    let start = std::env::args_os()
        .nth(1)
        .map_or_else(|| home.clone(), PathBuf::from);
    let mut start = std::fs::canonicalize(&start).unwrap_or(start);
    // Given a file, show it in its folder.
    let mut select = None;
    if start.is_file() {
        select = start.file_name().map(ToOwned::to_owned);
        start.pop();
    }

    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh = queue.handle();
    let mut event_loop: EventLoop<App> = EventLoop::try_new()?;
    WaylandSource::new(conn.clone(), queue).insert(event_loop.handle())?;

    let compositor = CompositorState::bind(&globals, &qh)?;
    let shell = XdgShell::bind(&globals, &qh)?;
    let shm = Shm::bind(&globals, &qh)?;

    let (sender, messages) = channel::channel();
    event_loop
        .handle()
        .insert_source(messages, |event, _, app: &mut App| {
            if let channel::Event::Msg(message) = event {
                app.message(message);
            }
        })?;

    let mut browser = Browser::new(start);
    if select.is_some() {
        browser.reload(select);
    }
    let window = shell.create_window(
        compositor.create_surface(&qh),
        WindowDecorations::RequestServer,
        &qh,
    );
    window.set_app_id("ferron-fm");
    window.set_title(browser.dir.display().to_string());
    window.set_min_size(Some((320, 200)));
    window.commit();

    let mut app = App {
        registry: RegistryState::new(&globals),
        seats: SeatState::new(&globals, &qh),
        outputs: OutputState::new(&globals, &qh),
        shm,
        window,
        loop_handle: event_loop.handle(),
        keyboard: None,
        pointer: None,
        pool: None,
        fonts: Fonts::new(),
        width: 900,
        height: 600,
        scale: 1,
        configured: false,
        dirty: false,
        frame_pending: false,
        last_draw: Instant::now(),
        exit: false,
        browser,
        modifiers: Modifiers::default(),
        scroll: 0.0,
        swipe: SwipeTracker::default(),
        last_click: None,
        sender,
        running: None,
        close_warned: false,
        closing: false,
        notice: None,
        rename: None,
        name_next: None,
        clip: None,
        colors: Palette::load(),
        places: places::load(&home),
        store: sizes::Store::new(&home),
        rechecking: Arc::default(),
        sizes_for: None,
        checked: HashMap::new(),
        history: Vec::new(),
        workers: Vec::new(),
        home,
        hits: view::Hits::default(),
        sizes: HashMap::new(),
        sizing: Arc::default(),
        usage: None,
        last_scan: 0,
        data_manager: DataDeviceManagerState::bind(&globals, &qh).ok(),
        compositor,
        data_device: None,
        press: None,
        drag: None,
        drop_hover: None,
        dropping: None,
        menu: None,
        watcher: None,
        refresh_due: false,
    };
    // Without inotify, F5 still works.
    if let Ok(watcher) = watch::Watcher::new() {
        let source = Generic::new(watcher.clone(), Interest::READ, Mode::Level);
        app.watcher = Some(watcher);
        event_loop
            .handle()
            .insert_source(source, |_, _, app: &mut App| {
                app.folder_changed();
                Ok(PostAction::Continue)
            })?;
    }

    while !app.exit {
        // Sleep until input arrives; wake once more only to free held buffers.
        let timeout = app
            .pool
            .is_some()
            .then(|| IDLE_RELEASE.saturating_sub(app.last_draw.elapsed()));
        if let Some(request) = app.browser.take_request() {
            app.read(request);
        }
        event_loop.dispatch(timeout, &mut app)?;
        if app.configured && app.dirty && !app.frame_pending {
            app.draw(&qh);
        } else if app.pool.is_some() && app.last_draw.elapsed() >= IDLE_RELEASE {
            app.release_buffers();
        }
    }
    // Let an unfinished count keep what it has listed.
    app.sizing.store(true, Ordering::Relaxed);
    app.rechecking.store(true, Ordering::Relaxed);
    let workers = std::mem::take(&mut app.workers);
    // The window goes at once; the saving need not be watched.
    drop(app);
    for worker in workers {
        let _ = worker.join();
    }
    Ok(())
}
