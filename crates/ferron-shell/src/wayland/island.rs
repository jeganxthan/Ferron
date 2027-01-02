//! Ferron AI conversation. It grows out of the Dynamic Island at the top of the screen.
use super::*;
use crate::dynamic_island::Placement;
use history::{Hit, History, Page};
use voice::{Event, Voice};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixDatagram,
    path::PathBuf,
    thread,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    time::{Duration, Instant},
};

#[path = "island_voice.rs"]
pub(super) mod voice;
#[path = "island_history.rs"]
mod history;
#[path = "island_answer.rs"]
mod answer;
#[path = "island_sessions.rs"]
pub(super) mod sessions;
#[path = "island_code.rs"]
pub(super) mod code;

const WIDTH: i32 = 680;
const HEIGHT: i32 = 580;
/// Matches the resting island drawn by the top bar.
const REST: (f32, f32) = (120., 25.);
const OPEN_WIDTH: f32 = 520.;
const INPUT_HEIGHT: f32 = 58.;
const TEXT_X: f32 = 64.;
/// Distance of the button centers from the right edge.
const MIC: f32 = 74.;
const VOLUME: f32 = 34.;
/// A typed command counts as finished after this pause.
const IDLE: Duration = Duration::from_millis(900);
const BUTTON: f32 = 16.;
/// Left of the other buttons.
const HISTORY: f32 = 114.;
/// Opens Claude Code.
const CODE: f32 = 154.;
const INPUT_RIGHT: f32 = CODE + BUTTON + 10.;
const CODE_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><path d="M5 7.5l5 4.5-5 4.5M12.5 17.5H19"/></svg>"#;
const HISTORY_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M4 12a8.2 8.2 0 1 0 2.6-6L4 8.3M4 3.8v4.5h4.5M12 7.6V12l3 1.9"/></svg>"#;
const MIC_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><rect x="8.5" y="2.5" width="7" height="12" rx="3.5"/><path d="M5 11.5a7 7 0 0 0 14 0M12 18.5v3"/></svg>"#;
const MIC_OFF_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M15.5 9.5V6a3.5 3.5 0 0 0-6.8-1.1M8.5 8.5V11a3.5 3.5 0 0 0 5.6 2.8M5 11.5a7 7 0 0 0 11.3 5.5M19 11.5a7 7 0 0 1-.6 2.8M12 18.5v3M3.5 3.5l17 17"/></svg>"#;
const VOLUME_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6.5 9H3v6h3.5L11 19zM15 9a4.2 4.2 0 0 1 0 6M17.8 6.2a8.2 8.2 0 0 1 0 11.6"/></svg>"#;
const MUTED_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M11 5 6.5 9H3v6h3.5L11 19zM16 9.5l5 5M21 9.5l-5 5"/></svg>"#;
/// One wheel step or arrow key.
const SCROLL: f32 = 48.;
const MAX_INPUT: usize = 2000;

fn socket() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join("ferron-island.sock"))
}

/// Opens or closes the island of the running shell.
pub fn toggle() -> std::io::Result<()> {
    request(b"toggle")
}

/// Reads the newest answer aloud, or stops the voice.
pub fn speak() -> std::io::Result<()> {
    request(b"speak")
}

/// Opens or closes the Claude Code sessions.
pub fn code_sessions() -> std::io::Result<()> {
    request(b"code")
}

fn request(message: &[u8]) -> std::io::Result<()> {
    let path = socket().ok_or_else(|| std::io::Error::other("XDG_RUNTIME_DIR is not set"))?;
    UnixDatagram::unbound()?.send_to(message, path).map(drop)
}

/// A spring that can change direction at any time without a jump.
#[derive(Clone, Copy)]
struct Spring {
    value: f32,
    velocity: f32,
}

impl Spring {
    fn step(&mut self, target: f32, dt: f32, bouncy: bool) {
        let (stiffness, damping) = if bouncy { (260., 25.) } else { (420., 41.) };
        let steps = (dt / 0.002).ceil().max(1.);
        let dt = dt / steps;
        for _ in 0..steps as usize {
            self.velocity +=
                ((target - self.value) * stiffness - self.velocity * damping) * dt;
            self.value += self.velocity * dt;
        }
    }

    fn settled(&self, target: f32) -> bool {
        (self.value - target).abs() < 0.3 && self.velocity.abs() < 4.
    }
}

#[derive(Default)]
struct Input {
    text: String,
    /// Byte offset, always on a character boundary.
    cursor: usize,
    /// Where live speech is being written.
    heard: Option<std::ops::Range<usize>>,
    /// Some of it was pasted, so it only runs with Enter.
    pasted: bool,
}

impl Input {
    /// Replaces what was heard so far with a newer version.
    fn dictate(&mut self, text: &str) {
        let range = self.heard.take().unwrap_or(self.cursor..self.cursor);
        self.delete(range.start, range.end);
        if !text.is_empty() {
            if !self.text[..range.start].is_empty() && !self.text[..range.start].ends_with(' ') {
                self.insert(" ");
            }
            self.insert(text);
        }
        self.heard = Some(range.start..self.cursor);
    }
    /// Whether there is anything besides the live speech.
    fn typed(&self) -> bool {
        let heard = self.heard.clone().unwrap_or(0..0);
        !self.text[..heard.start].trim().is_empty() || !self.text[heard.end..].trim().is_empty()
    }
    fn insert(&mut self, text: &str) -> bool {
        let text: String = text.chars().filter(|c| !c.is_control()).collect();
        if text.is_empty() || self.text.len() + text.len() > MAX_INPUT {
            return false;
        }
        self.text.insert_str(self.cursor, &text);
        self.cursor += text.len();
        true
    }
    /// Adds as much of `text` as fits, on one line.
    fn paste(&mut self, text: &str) {
        let mut text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut room = MAX_INPUT.saturating_sub(self.text.len()).min(text.len());
        while !text.is_char_boundary(room) {
            room -= 1;
        }
        text.truncate(room);
        if self.insert(&text) {
            self.pasted = true;
        }
    }
    fn left(&self) -> usize {
        self.text[..self.cursor].char_indices().next_back().map_or(0, |(i, _)| i)
    }
    fn right(&self) -> usize {
        self.text[self.cursor..].chars().next().map_or(self.cursor, |c| self.cursor + c.len_utf8())
    }
    fn word_left(&self) -> usize {
        let before = self.text[..self.cursor].trim_end();
        before
            .char_indices()
            .rev()
            .find(|(_, c)| c.is_whitespace())
            .map_or(0, |(i, c)| i + c.len_utf8())
    }
    fn delete(&mut self, from: usize, to: usize) {
        self.text.replace_range(from..to, "");
        self.cursor = from;
    }
    fn key(&mut self, event: &KeyEvent, ctrl: bool, shortcut: bool) {
        match event.keysym {
            Keysym::BackSpace => {
                let from = if ctrl { self.word_left() } else { self.left() };
                self.delete(from, self.cursor);
            }
            Keysym::Delete => self.delete(self.cursor, self.right()),
            Keysym::Left => self.cursor = if ctrl { self.word_left() } else { self.left() },
            Keysym::Right => self.cursor = self.right(),
            Keysym::Home => self.cursor = 0,
            Keysym::End => self.cursor = self.text.len(),
            _ if ctrl || shortcut => {}
            _ => {
                if let Some(text) = &event.utf8 {
                    self.insert(text);
                }
            }
        }
    }
}

/// Ctrl+V, Ctrl+Shift+V or Shift+Insert.
fn is_paste(key: Keysym, m: &Modifiers) -> bool {
    !m.alt && !m.logo && (m.ctrl && matches!(key, Keysym::v | Keysym::V) || m.shift && !m.ctrl && key == Keysym::Insert)
}

/// Reads the text in the clipboard. `None` if it has none.
fn clipboard_text(limit: usize) -> std::sync::mpsc::Receiver<Option<String>> {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let text = (|| {
            let mut child = Command::new("wl-paste")
                .args(["--no-newline", "--type", "text"])
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .ok()?;
            let mut bytes = Vec::new();
            // More than this does not fit anyway.
            let read = std::io::Read::read_to_end(&mut std::io::Read::take(child.stdout.take()?, limit as u64), &mut bytes);
            let _ = child.kill();
            let _ = child.wait();
            read.ok()?;
            Some(String::from_utf8_lossy(&bytes).into_owned()).filter(|text| !text.trim().is_empty())
        })();
        let _ = tx.send(text);
    });
    rx
}

/// The installed `ferron-ai`, next to this shell when possible.
fn program() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("ferron-ai")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| "ferron-ai".into())
}

/// Talks to one `ferron-ai serve` process, which remembers the conversation.
pub(super) struct Ai {
    tx: std::sync::mpsc::Sender<Ask>,
    busy: bool,
    /// The question is a desktop command that was understood without a model.
    command: bool,
    /// Read the next answer aloud as soon as it arrives.
    speak_next: bool,
    history: History,
    voice: Voice,
    code: code::Code,
}

enum Ask {
    Question(String),
    /// An unfinished text. Clear commands in it run right away.
    Live { text: String, idle: bool },
}

pub(super) enum Reply {
    Answer(String),
    Live { text: String, status: Option<String>, complete: bool },
}

struct Engine {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Engine {
    fn start() -> Option<Self> {
        let mut child = Command::new(program())
            .arg("serve")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        let stdin = child.stdin.take()?;
        let stdout = BufReader::new(child.stdout.take()?);
        Some(Self { child, stdin, stdout })
    }
    fn ask(&mut self, request: &serde_json::Value) -> Option<serde_json::Value> {
        let mut line = request.to_string();
        line.push('\n');
        self.stdin.write_all(line.as_bytes()).ok()?;
        line.clear();
        self.stdout.read_line(&mut line).ok()?;
        serde_json::from_str(&line).ok()
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Ai {
    pub fn start(replies: Sender<Reply>, events: Sender<(u64, Event)>, sessions: Sender<sessions::Message>) -> Self {
        let (tx, rx) = std::sync::mpsc::channel::<Ask>();
        thread::Builder::new()
            .name("ferron-island".into())
            .spawn(move || {
                // The last shell may have stopped while music was turned down for its voice.
                if socket().is_some_and(|p| p.with_file_name("ferron-ducked").exists()) {
                    let _ = Command::new(program()).arg("volume-restore").status();
                }
                let mut engine: Option<Engine> = None;
                while let Ok(mut ask) = rx.recv() {
                    // Only the newest unfinished text matters.
                    while let Ask::Live { .. } = ask
                        && let Ok(newer) = rx.try_recv()
                    {
                        ask = newer;
                    }
                    if engine.is_none() {
                        engine = Engine::start();
                    }
                    let request = match &ask {
                        Ask::Question(text) => serde_json::json!(text),
                        Ask::Live { text, idle } => serde_json::json!({"live": text, "idle": idle}),
                    };
                    let reply = engine.as_mut().and_then(|e| e.ask(&request));
                    if reply.is_none() {
                        engine = None;
                    }
                    let reply = match ask {
                        Ask::Question(_) => Reply::Answer(
                            reply.as_ref().and_then(|r| r.as_str()).map_or_else(
                                || "Ferron AI stopped responding. Install or update ferron-ai, then try again.".into(),
                                str::to_owned,
                            ),
                        ),
                        Ask::Live { text, .. } => {
                            let reply = reply.unwrap_or_default();
                            Reply::Live {
                                text,
                                status: reply["status"].as_str().map(str::to_owned),
                                complete: reply["complete"] == true,
                            }
                        }
                    };
                    if replies.send(reply).is_err() {
                        return;
                    }
                }
            })
            .expect("start Ferron AI thread");
        Self {
            tx,
            busy: false,
            command: false,
            speak_next: false,
            history: History::default(),
            voice: Voice::new(events),
            code: code::Code::new(sessions),
        }
    }
}

type EventQueue = channel::Channel<(u64, Event)>;

pub(super) fn install(
    handle: &calloop::LoopHandle<'_, ShellApp>,
    replies: channel::Channel<Reply>,
    events: EventQueue,
) {
    handle
        .insert_source(events, |event, _, app| {
            if let ChannelEvent::Msg((id, event)) = event {
                app.island_voice(id, event);
            }
        })
        .expect("register voice events");
    handle
        .insert_source(replies, |event, _, app| {
            let ChannelEvent::Msg(reply) = event else { return };
            let reply = match reply {
                Reply::Answer(reply) => reply,
                Reply::Live { text, status, complete } => {
                    app.island_live(&text, status, complete);
                    return;
                }
            };
            {
                let ai = &mut app.island_ai;
                ai.busy = false;
                let question = app.island.as_ref().map(|i| i.question.clone()).unwrap_or_default();
                let id = ai.history.add(&question, &reply, ai.command);
                if std::mem::take(&mut ai.speak_next) {
                    ai.voice.silence();
                    ai.voice.speak(id, &reply);
                } else if app.island.as_ref().is_some_and(|i| !i.closing && i.power.is_none()) {
                    ai.voice.announce(id, &reply);
                } else {
                    // Load the voice now, so the shortcut starts it at once.
                    ai.voice.prepare(id, &reply);
                }
                if let Some(island) = app.island.as_mut().filter(|i| i.page == Page::Code) {
                    // The answer waits on its own page.
                    island.compact_drawn = false;
                    island.question.clear();
                } else if let Some(island) = app.island.as_mut() {
                    island.page = Page::Answer;
                    island.compact_drawn = false;
                    island.question.clear();
                    island.unread = island.closing || island.power.is_some();
                    island.answer = reply;
                    island.wrapped = None;
                    island.scroll = 0.;
                }
            }
        })
        .expect("register Ferron AI replies");

    let (tx, rx) = channel::channel();
    thread::spawn(move || {
        let Some(path) = socket() else { return };
        let _ = std::fs::remove_file(&path);
        let socket = match UnixDatagram::bind(&path) {
            Ok(socket) => socket,
            Err(error) => {
                eprintln!("Ferron island shortcut unavailable: {error}");
                return;
            }
        };
        let mut buf = [0; 32];
        while let Ok(n) = socket.recv(&mut buf) {
            let request = match &buf[..n] {
                b"toggle" => Request::Toggle,
                b"speak" => Request::Speak,
                b"code" => Request::Code,
                b"confirm-shutdown" => Request::Power(Power::Shutdown),
                b"confirm-reboot" => Request::Power(Power::Reboot),
                _ => continue,
            };
            if tx.send(request).is_err() {
                return;
            }
        }
    });
    handle
        .insert_source(rx, |event, _, app| {
            if let ChannelEvent::Msg(request) = event {
                if let Request::Power(power) = request {
                    if app.island.as_ref().is_some_and(|i| i.power.is_some()) { return; }
                    app.show_island(None, Show::Power);
                    app.island_ai.voice.stop_listening();
                    app.island_ai.voice.stop_speaking();
                    if let Some(i) = app.island.as_mut() {
                        i.power = Some((power, Instant::now()));
                        i.held = None;
                        i.input = Input::default();
                    }
                } else if request == Request::Speak {
                    app.toggle_voice();
                } else if request == Request::Code {
                    app.toggle_code();
                } else {
                    app.toggle_island(None);
                }
            }
        })
        .expect("register island shortcut");
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Request { Toggle, Speak, Code, Power(Power) }

/// Why the island appears.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Show { Open, Power, Voice }

#[derive(Clone, Copy, Debug, PartialEq)]
enum Power { Shutdown, Reboot }

impl Power {
    fn label(self) -> &'static str {
        match self { Self::Shutdown => "Shut Down", Self::Reboot => "Restart" }
    }
    fn confirm(self) {
        let action = match self { Self::Shutdown => "poweroff", Self::Reboot => "reboot" };
        thread::spawn(move || {
            if !Command::new("/usr/bin/systemctl").arg(action).status().is_ok_and(|s| s.success()) {
                eprintln!("Ferron: system refused {action}");
            }
        });
    }
}

const POWER_TIMEOUT: Duration = Duration::from_secs(20);

fn power_click(x: f64, y: f64, elapsed: Duration) -> Option<bool> {
    if !(76.0..112.0).contains(&y) || elapsed >= POWER_TIMEOUT { return None; }
    let x = x - (WIDTH as f64 - 560.) / 2.;
    if (58.0..272.0).contains(&x) { return Some(false); }
    if (288.0..502.0).contains(&x) && elapsed >= Duration::from_millis(600) {
        return Some(true);
    }
    None
}

pub(super) struct Island {
    power: Option<(Power, Instant)>,
    pub layer: LayerSurface,
    viewport: Option<WpViewport>,
    frac_scale: Option<WpFractionalScaleV1>,
    pool: Option<SlotPool>,
    pub scale: f64,
    pub configured: bool,
    /// The last frame is not on screen yet.
    pub waiting: bool,
    focused: bool,
    closing: bool,
    rest: (f32, f32),
    region: (i32, i32),
    view: View,
    last: Instant,
    input: Input,
    answer: String,
    wrapped: Option<answer::Layout>,
    page: Page,
    unread: bool,
    compact_drawn: bool,
    copying: Option<(usize, std::sync::mpsc::Receiver<bool>)>,
    copied: Option<(usize, Instant)>,
    pasting: Option<std::sync::mpsc::Receiver<Option<String>>>,
    pointer: Option<(f64, f64)>,
    /// Where the answer is scrolling to. The view follows it.
    scroll: f32,
    /// Shown in place of the hint while Ferron thinks.
    question: String,
    /// Explains why voice stopped. Cleared by the next key or click.
    notice: Option<String>,
    /// The text that was last checked for commands, and when it changed.
    checked: (String, Instant),
    /// Whether the text was checked again after a pause.
    idle: bool,
    /// The speaker paused after the live text.
    pause: bool,
    /// Enter was pressed while still listening.
    send: bool,
    hover: Option<Button>,
    modifiers: Modifiers,
    held: Option<(KeyEvent, Instant)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Button {
    Code,
    History,
    Mic,
    Volume,
}

/// `code` is whether Claude Code is installed. Without it there is no button for it.
fn button_at(page: Page, code: bool, x: f64, y: f64) -> Option<Button> {
    let right = (WIDTH as f32 + page.width()) / 2.;
    [(Button::Code, CODE), (Button::History, HISTORY), (Button::Mic, MIC), (Button::Volume, VOLUME)].into_iter().filter(|(b, _)| code || *b != Button::Code).find_map(|(button, offset)| {
        let (dx, dy) = (x as f32 - (right - offset), y as f32 - INPUT_HEIGHT / 2.);
        (dx.abs() <= 20. && dy.abs() <= 20.).then_some(button)
    })
}

/// Everything that moves.
struct View {
    width: Spring,
    height: Spring,
    caret: Option<f32>,
    phase: f32,
    /// Jumps on every key and fades, so the blob reacts to typing.
    energy: f32,
    thinking: f32,
    level: f32,
    mic: f32,
    sound: f32,
    hover: [f32; 4],
    scroll: f32,
    /// Claude Code is installed and has a button.
    code: bool,
}

impl View {
    fn still(rest: (f32, f32)) -> Self {
        let still = |value| Spring { value, velocity: 0. };
        Self {
            width: still(rest.0),
            height: still(rest.1),
            caret: None,
            phase: 0.,
            energy: 0.,
            thinking: 0.,
            level: 0.,
            mic: 0.,
            sound: 0.,
            hover: [0.; 4],
            scroll: 0.,
            code: false,
        }
    }
}

impl Drop for Island {
    fn drop(&mut self) {
        if let Some(scale) = self.frac_scale.take() {
            scale.destroy();
        }
        if let Some(viewport) = self.viewport.take() {
            viewport.destroy();
        }
    }
}

impl Island {
    fn target(&self, history: &History, code: &code::Code) -> (f32, f32) {
        if self.closing {
            return self.rest;
        }
        if self.power.is_some() { return (OPEN_WIDTH, 132.); }
        let answer = self.wrapped.as_ref().map_or(0., answer::Layout::view);
        let content = match self.page {
            Page::List => history.view(),
            Page::Code => code.view(),
            _ => answer,
        };
        (self.page.width(), self.page.top() + content)
    }

    fn show(&mut self, page: Page, answer: String) {
        self.page = page;
        self.answer = answer;
        self.wrapped = None;
        self.scroll = 0.;
        self.view.scroll = 0.;
        self.copying = None;
        self.copied = None;
    }

    fn set_input(&mut self, text: String) {
        self.input = Input { cursor: text.len(), text, ..Input::default() };
    }

    fn focus(&mut self, on: bool) {
        self.focused = on;
        self.held = None;
        self.layer.set_keyboard_interactivity(if on {
            KeyboardInteractivity::Exclusive
        } else {
            KeyboardInteractivity::None
        });
        self.layer.commit();
    }

    fn scroll(&mut self, distance: f32, history: &History, code: &mut code::Code) {
        let hidden = match self.page {
            Page::Code => code.hidden(),
            Page::List => history.hidden(),
            _ => self.wrapped.as_ref().map_or(0., answer::Layout::hidden),
        };
        self.scroll = (self.scroll + distance).clamp(0., hidden);
        if self.page == Page::Code && let Some(session) = code.sessions.current_mut() {
            session.stick = self.scroll >= hidden - 2.;
        }
    }

    fn edit(&mut self, event: &KeyEvent) {
        let m = self.modifiers;
        self.notice = None;
        let before = (self.input.text.clone(), self.input.cursor);
        self.input.key(event, m.ctrl, m.logo || m.alt);
        if before != (self.input.text.clone(), self.input.cursor) {
            // From here on the words belong to the person typing.
            self.input.heard = None;
        }
        self.view.energy = 1.;
    }
}

impl ShellApp {
    pub(super) fn toggle_island(&mut self, output: Option<&wl_output::WlOutput>) {
        match &self.island {
            Some(island) if !island.closing => self.close_island(),
            _ => self.open_island(output),
        }
    }

    fn close_island(&mut self) {
        if let Some(island) = self.island.as_mut() {
            island.power = None;
            island.closing = true;
            island.focus(false);
        }
        // The microphone never runs behind a closed island. An answer can be heard to its end.
        self.island_ai.voice.stop_listening();
    }

    fn open_island(&mut self, output: Option<&wl_output::WlOutput>) {
        self.show_island(output, Show::Open);
    }

    /// Super+Alt+Space: reads the answer on screen or the newest one, or stops the voice.
    fn toggle_voice(&mut self) {
        if self.ai == Placement::Hidden || self.island.as_ref().is_some_and(|i| i.power.is_some()) {
            return;
        }
        if self.island_ai.voice.speaking() {
            self.stop_voice();
            return;
        }
        if self.island_ai.busy {
            self.island_ai.speak_next = !self.island_ai.speak_next;
            return;
        }
        let page = self.island.as_ref().filter(|i| !i.closing).map(|i| i.page);
        let history = &self.island_ai.history;
        let entry = match page {
            Some(Page::Entry(id)) => history.find(id),
            _ => history.latest.as_ref(),
        };
        match entry.map(|e| e.id) {
            Some(id) => self.speak_entry(id),
            // There is nothing to read yet.
            None => self.open_island(None),
        }
    }

    fn stop_voice(&mut self) {
        self.island_ai.voice.silence();
        if let Some(island) = self.island.as_mut().filter(|i| i.closing) {
            island.unread = false;
            island.compact_drawn = false;
        }
    }

    fn speak_entry(&mut self, id: u64) {
        let Some(entry) = self.island_ai.history.find(id).cloned() else { return };
        if self.island.is_none() {
            self.show_island(None, Show::Voice);
            if let Some(island) = self.island.as_mut() {
                island.answer = entry.answer.clone();
            }
        }
        self.island_ai.voice.stop_listening();
        self.island_ai.voice.speak(id, &entry.answer);
        if let Some(island) = self.island.as_mut() {
            island.compact_drawn = false;
            if !self.island_ai.voice.speaking() {
                island.notice = Some("Nothing to read aloud.".into());
            }
        }
    }

    fn island_page(&mut self, page: Page) {
        let Some(island) = self.island.as_mut() else { return };
        let history = &self.island_ai.history;
        let entry = match page {
            Page::Entry(id) => history.find(id),
            _ => history.latest.as_ref(),
        };
        // An answer that is still on its way has no text yet.
        let answer = if page == Page::Answer && self.island_ai.busy { None } else { entry };
        island.show(page, answer.map(|e| e.answer.clone()).unwrap_or_default());
    }

    fn history_click(&mut self, hit: Hit) {
        let page = self.island.as_ref().map(|i| i.page).unwrap_or_default();
        match hit {
            Hit::Back if page == Page::List => self.island_page(Page::Answer),
            Hit::Back => self.island_page(Page::List),
            Hit::Open(id) => self.island_page(Page::Entry(id)),
            Hit::Speak(id) if self.island_ai.voice.subject() == Some(id) => self.stop_voice(),
            Hit::Speak(id) => self.speak_entry(id),
            Hit::Clear => {
                self.stop_voice();
                self.island_ai.history.clear();
                self.island_page(Page::List);
            }
        }
    }

    fn show_island(&mut self, output: Option<&wl_output::WlOutput>, show: Show) {
        let power = show == Show::Power;
        let rest = match self.ai {
            Placement::Hidden if power => (REST.0, 0.),
            Placement::Hidden => return,
            Placement::Island => REST,
            // Without a resting island it slides out of the screen edge.
            Placement::Button => (REST.0, 0.),
        };
        if show != Show::Voice {
            self.close_popup();
        }
        if !power {
            // Settings can add and remove the plugin at any time.
            self.island_ai.code.sessions.find_plugin();
        }
        if let Some(island) = self.island.as_mut() {
            island.view.code = self.island_ai.code.sessions.plugin.is_some();
            let news = self.island_ai.code.sessions.notice().is_some_and(|n| n != sessions::Notice::Working);
            if island.closing && !power && island.page == Page::Code && !news {
                // Claude Code goes on behind its own button and shortcut.
                let answer = self.island_ai.history.latest.as_ref().filter(|_| !self.island_ai.busy).map(|e| e.answer.clone());
                island.show(Page::Answer, answer.unwrap_or_default());
            } else if island.closing && !power && !matches!(island.page, Page::Answer | Page::Code) {
                let answer = self.island_ai.history.latest.as_ref().map(|e| e.answer.clone());
                island.show(Page::Answer, answer.unwrap_or_default());
            }
            island.closing = false;
            island.compact_drawn = false;
            if !power { island.unread = false; }
            island.focus(true);
            return;
        }
        let layer = self.layer_shell.create_layer_surface(
            &self.qh,
            self.compositor.create_surface(&self.qh),
            Layer::Overlay,
            Some("ferron-island"),
            output,
        );
        layer.set_anchor(Anchor::TOP);
        layer.set_size(WIDTH as u32, HEIGHT as u32);
        layer.set_exclusive_zone(-1);
        let surf = layer.wl_surface();
        let viewport = self.viewporter.as_ref().map(|v| v.get_viewport(surf, &self.qh, ()));
        let frac_scale = self
            .frac_mgr
            .as_ref()
            .map(|m| m.get_fractional_scale(surf, &self.qh, ScaleTarget::Island));
        let scale = if viewport.is_some() {
            self.bars.values().map(|b| b.scale).fold(1., f64::max)
        } else {
            1.
        };
        // Settings can change it while the island is closed.
        self.island_ai.voice.muted = crate::dynamic_island::muted();
        let mut island = Island {
            power: None,
            layer,
            viewport,
            frac_scale,
            pool: None,
            scale,
            configured: false,
            waiting: false,
            focused: false,
            closing: false,
            rest,
            region: (0, 0),
            view: View::still(rest),
            last: Instant::now(),
            input: Input::default(),
            answer: String::new(),
            wrapped: None,
            page: Page::Answer,
            unread: false,
            compact_drawn: false,
            copying: None,
            copied: None,
            pasting: None,
            pointer: None,
            scroll: 0.,
            question: String::new(),
            notice: None,
            checked: (String::new(), Instant::now()),
            idle: true,
            pause: false,
            send: false,
            hover: None,
            modifiers: Modifiers::default(),
            held: None,
        };
        island.view.code = self.island_ai.code.sessions.plugin.is_some();
        // The voice alone needs no keyboard.
        island.closing = show == Show::Voice;
        island.focus(show != Show::Voice);
        self.island = Some(island);
    }

    /// Returns whether the island used the key.
    pub(super) fn island_key(&mut self, event: &KeyEvent) -> bool {
        if self.island.as_ref().is_some_and(|i| i.focused && i.power.is_none()) && self.code_key(event) {
            return true;
        }
        let Some(island) = self.island.as_mut().filter(|i| i.focused) else {
            return false;
        };
        match event.keysym {
            Keysym::Escape => self.close_island(),
            _ if island.power.is_some() => return true,
            Keysym::Return | Keysym::KP_Enter => self.submit_island(false),
            Keysym::Up => island.scroll(-SCROLL, &self.island_ai.history, &mut self.island_ai.code),
            Keysym::Down => island.scroll(SCROLL, &self.island_ai.history, &mut self.island_ai.code),
            Keysym::Page_Up => island.scroll(40. - answer::MAX_VIEW, &self.island_ai.history, &mut self.island_ai.code),
            Keysym::Page_Down => island.scroll(answer::MAX_VIEW - 40., &self.island_ai.history, &mut self.island_ai.code),
            key if is_paste(key, &island.modifiers) => {
                island.held = None;
                let limit = if island.page == Page::Code { 200_000 } else { 4 * MAX_INPUT };
                island.pasting = Some(clipboard_text(limit));
            }
            _ => {
                let dictating = island.input.heard.is_some();
                island.edit(event);
                if dictating && island.input.heard.is_none() {
                    // Listening starts again and adds to the edited text.
                    self.island_ai.voice.stop_listening();
                }
                island.held = Some((event.clone(), Instant::now() + Duration::from_millis(400)));
            }
        }
        true
    }

    pub(super) fn island_key_released(&mut self, event: &KeyEvent) {
        if let Some(island) = self.island.as_mut() {
            island.held.take_if(|(held, _)| held.raw_code == event.raw_code);
        }
    }

    /// The release of a held key goes to whoever has the keyboard now. Without this the key
    /// would repeat forever, for example when a command opens a window on another screen.
    pub(super) fn island_keyboard_left(&mut self) {
        if let Some(island) = self.island.as_mut() {
            island.held = None;
            island.modifiers = Modifiers::default();
        }
    }

    pub(super) fn island_modifiers(&mut self, modifiers: Modifiers) {
        if let Some(island) = self.island.as_mut() {
            island.modifiers = modifiers;
        }
    }

    /// `command` marks text that needed no model, which keeps it out of the history.
    fn submit_island(&mut self, command: bool) {
        let Some(island) = self.island.as_mut() else { return };
        if island.page == Page::Code && island.power.is_none() {
            return self.submit_code();
        }
        let text = island.input.text.trim().to_owned();
        if self.island_ai.busy || island.power.is_some() {
            return;
        }
        if text.is_empty() || island.input.heard.is_some() && self.island_ai.voice.listening() {
            // Send the complete sentence instead of the live text.
            island.send = self.island_ai.voice.listening();
            self.island_ai.voice.finish_listening();
            return;
        }
        if matches!(text.to_ascii_lowercase().as_str(), "exit" | "quit") {
            self.close_island();
            return;
        }
        if let Some(folder) = sessions::requested(&text) {
            self.island_ai.voice.stop_listening();
            return self.show_code(&folder);
        }
        // The island keeps the keyboard, so the next question can be typed right away.
        island.input = Input::default();
        // A key that is still down belongs to the sent text.
        island.held = None;
        island.send = false;
        island.question = text.clone();
        island.notice = None;
        island.show(Page::Answer, String::new());
        self.island_ai.command = command;
        self.island_ai.speak_next = false;
        self.island_ai.voice.silence();
        self.island_ai.voice.stop_listening();
        self.island_ai.busy = self.island_ai.tx.send(Ask::Question(text)).is_ok();
    }

    /// Returns whether the event was on the island.
    pub(super) fn island_pointer(&mut self, event: &PointerEvent) -> bool {
        let Some(island) = self
            .island
            .as_mut()
            .filter(|i| i.layer.wl_surface() == &event.surface)
        else {
            return false;
        };
        if island.closing {
            let code = self.island_ai.code.sessions.notice().is_some();
            let own = self.island_ai.busy || island.unread || self.island_ai.voice.speaking();
            if (own || code) && matches!(event.kind, PointerEventKind::Press { button: BTN_LEFT, .. }) {
                self.open_island(None);
                // The pill shows Ferron's own state first.
                if !own {
                    self.show_code("");
                }
            }
            return true;
        }
        if let Some((power, start)) = island.power {
            if matches!(event.kind, PointerEventKind::Press { button: BTN_LEFT, .. })
                && let Some(approved) = power_click(event.position.0, event.position.1, start.elapsed())
            {
                self.close_island();
                if approved { power.confirm(); }
            }
            return true;
        }
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                island.hover = button_at(island.page, island.view.code, event.position.0, event.position.1);
                island.pointer = Some(event.position);
            }
            PointerEventKind::Leave { .. } => {
                island.hover = None;
                island.pointer = None;
            }
            PointerEventKind::Press { button: BTN_LEFT, .. } if !island.closing => {
                island.notice = None;
                let hit = history::hit(island.page, &self.island_ai.history, island.view.scroll, event.position);
                if let Some(hit) = hit {
                    self.history_click(hit);
                    return true;
                }
                if island.page == Page::Code && event.position.1 >= INPUT_HEIGHT as f64 {
                    let code = &self.island_ai.code;
                    if let Some(hit) = code.hit(event.position) {
                        self.code_click(hit);
                    } else if !code.picking()
                        && let Some(session) = code.sessions.current()
                        && let Some(index) = session.layout.copy_at(island.view.scroll, code::TOP, event.position) {
                        island.copying = Some((index, answer::copy(session.layout.cards[index].code.clone())));
                    }
                    return true;
                }
                if island.page != Page::List
                    && let Some(answer) = &island.wrapped
                    && let Some(index) = answer.copy_at(island.view.scroll, island.page.top(), event.position) {
                    island.copying = Some((index, answer::copy(answer.cards[index].code.clone())));
                    return true;
                }
                let voice = &mut self.island_ai.voice;
                match button_at(island.page, island.view.code, event.position.0, event.position.1) {
                    Some(Button::Code) => {
                        if island.page == Page::Code {
                            self.leave_code();
                            self.island_page(Page::Answer);
                        } else {
                            self.show_code("");
                        }
                    }
                    Some(Button::History) => {
                        let open = matches!(island.page, Page::Answer | Page::Code);
                        self.leave_code();
                        self.island_page(if open { Page::List } else { Page::Answer });
                    }
                    Some(Button::Mic) => {
                        voice.mic = !voice.mic;
                        if voice.mic {
                            // Talking over an answer stops it.
                            voice.stop_speaking();
                        } else {
                            voice.stop_listening();
                            // Keep the live text so it can be edited or sent.
                            island.input.heard = None;
                        }
                    }
                    Some(Button::Volume) => {
                        voice.muted = !voice.muted;
                        if voice.muted {
                            voice.silence();
                        }
                        if let Err(error) = crate::dynamic_island::set_muted(voice.muted) {
                            eprintln!("Ferron AI volume setting: {error}");
                        }
                    }
                    None => {}
                }
            }
            PointerEventKind::Axis { vertical, .. } => {
                if vertical.value120 != 0 {
                    island.scroll(vertical.value120 as f32 / 120. * SCROLL, &self.island_ai.history, &mut self.island_ai.code);
                } else if vertical.absolute.is_finite() {
                    // Touchpads move the answer along with the fingers.
                    island.scroll(vertical.absolute as f32, &self.island_ai.history, &mut self.island_ai.code);
                }
            }
            _ => {}
        }
        true
    }

    fn island_voice(&mut self, id: u64, event: Event) {
        let spoken_answer = self.island_ai.voice.from_speech(id);
        let Some(event) = self.island_ai.voice.accept(id, event) else { return };
        if let Some(island) = self.island.as_mut().filter(|i| i.closing) {
            island.compact_drawn = false;
            match event {
                // It was heard to the end.
                Event::Done if spoken_answer => island.unread = false,
                // Opening the island explains what went wrong.
                Event::Error(error) if spoken_answer => {
                    island.notice = Some(error);
                    island.unread = true;
                }
                _ => {}
            }
            return;
        }
        let Some(island) = self.island.as_mut().filter(|i| !i.closing && i.power.is_none()) else { return };
        match event {
            Event::Partial(text, pause) => {
                island.input.dictate(&text);
                island.pause = pause;
            }
            Event::Playing => {
                if island.input.heard.is_some() {
                    // The next command is more important than the last answer.
                    self.island_ai.voice.stop_speaking();
                } else {
                    self.island_ai.voice.stop_listening();
                }
            }
            Event::Text(text) => {
                island.input.dictate(&text);
                // Never send a half-written question on its own.
                // Claude Code gets nothing without Enter.
                let send = (!island.input.typed() || island.send) && island.page != Page::Code;
                island.input.heard = None;
                island.send = false;
                if send && !text.is_empty() {
                    self.submit_island(false);
                }
            }
            Event::Error(error) => {
                // Turn the microphone off instead of failing again and again.
                if !spoken_answer {
                    self.island_ai.voice.mic = false;
                }
                island.input.heard = None;
                island.send = false;
                island.notice = Some(error);
            }
            _ => {}
        }
    }

    /// Lets Ferron act on commands before the text is finished.
    fn check_island(&mut self) {
        let Some(island) = self.island.as_mut().filter(|i| !i.closing && i.page != Page::Code) else { return };
        // "Open Claude Code" belongs to the island itself.
        if island.input.heard.is_none() && island.input.text.to_lowercase().contains("claude") {
            return;
        }
        // Copied words may not be the user's own. Nothing in them runs before Enter.
        if island.input.text.is_empty() {
            island.input.pasted = false;
        } else if island.input.pasted {
            return;
        }
        let text = &island.input.text;
        let idle = if island.checked.0 != *text {
            island.checked = (text.clone(), Instant::now());
            island.idle = text.trim().is_empty();
            std::mem::take(&mut island.pause)
        } else if std::mem::take(&mut island.pause) {
            true
        } else if !island.idle && island.input.heard.is_none() && island.checked.1.elapsed() >= IDLE {
            // Typed commands end with a pause. The microphone reports its own.
            island.idle = true;
            true
        } else {
            return;
        };
        let _ = self.island_ai.tx.send(Ask::Live { text: text.clone(), idle });
    }

    fn island_live(&mut self, text: &str, status: Option<String>, complete: bool) {
        let busy = self.island_ai.busy;
        let Some(island) = self.island.as_mut().filter(|i| !i.closing && !busy && i.page != Page::Code) else { return };
        if let Some(status) = status {
            island.show(Page::Answer, status);
        }
        // Everything was understood and nothing was typed since, so Enter is not needed.
        if complete && !island.input.pasted && island.input.text == text {
            if island.input.heard.is_some() && self.island_ai.voice.listening() {
                self.island_ai.voice.command_complete();
            } else {
                self.submit_island(true);
            }
        }
    }

    /// Draws the next frame. The compositor paces it with frame callbacks.
    pub(super) fn paint_island(&mut self) -> Option<Duration> {
        if self.island.as_ref().and_then(|i| i.power).is_some_and(|(_, t)| t.elapsed() >= POWER_TIMEOUT) {
            self.close_island();
        }
        if self.island.as_ref().is_some_and(|i| i.power.is_none()) { self.check_island(); }
        let island = self.island.as_mut()?;
        let now = Instant::now();
        let voice = &mut self.island_ai.voice;
        // Listen only while the island is open, and never to Ferron's own voice.
        if voice.mic && island.power.is_none() && !island.closing && !self.island_ai.busy && !voice.playing() {
            voice.listen();
        }
        if let Some((event, at)) = island.held.take() {
            if now >= at {
                island.edit(&event);
                island.held = Some((event, now + Duration::from_millis(32)));
            } else {
                island.held = Some((event, at));
            }
        }
        if let Some(text) = island.pasting.as_ref().and_then(|rx| rx.try_recv().ok()) {
            island.pasting = None;
            if !island.closing {
                match text {
                    Some(text) => {
                        island.notice = None;
                        // Listening starts again and adds to the pasted text.
                        if island.input.heard.take().is_some() {
                            voice.stop_listening();
                        }
                        let code = &mut self.island_ai.code;
                        let aside = if island.page == Page::Code && !code.picking() {
                            code.sessions.current_mut().and_then(|s| code::set_aside(&text, &mut s.pastes))
                        } else {
                            None
                        };
                        island.input.paste(aside.as_deref().unwrap_or(&text));
                        island.view.energy = 1.;
                    }
                    None => island.notice = Some("There is no text to paste.".into()),
                }
            }
        }
        if !island.configured || island.waiting {
            // Frames stop while the screen is off. Keep the timers running.
            return Some(Duration::from_millis(250));
        }
        if island.wrapped.is_none() {
            island.wrapped = Some(answer::layout(&mut self.fonts, &island.answer, answer::TEXT_WIDTH));
            island.view.scroll = 0.;
        }

        if island.page == Page::Code && !island.closing {
            let code = &mut self.island_ai.code;
            code.prepare(&mut self.fonts, &island.input.text);
            let end = code.hidden();
            let follow = !code.picking() && code.sessions.current().is_some_and(|s| s.stick);
            island.scroll = if follow { end } else { island.scroll.min(end) };
        }

        let dt = now.saturating_duration_since(island.last).as_secs_f32().min(0.05);
        island.last = now;
        let busy = self.island_ai.busy;
        let speaking = self.island_ai.voice.speaking();
        let claude = self.island_ai.code.sessions.notice();
        let compact = island.closing && (busy || island.unread || speaking || claude.is_some());
        if compact && island.compact_drawn { return None; }
        let (w, h) = if compact {
            if busy || speaking || !island.unread && claude != Some(sessions::Notice::Working) { (140., 28.) } else { (120., 28.) }
        } else { island.target(&self.island_ai.history, &self.island_ai.code) };
        if let Some((index, rx)) = &island.copying && let Ok(ok) = rx.try_recv() {
            if ok { island.copied = Some((*index, now)); }
            else { island.notice = Some("Copy failed. Check wl-copy.".into()); }
            island.copying = None;
        }
        let copied = island.copied.filter(|(_,at)| at.elapsed() < Duration::from_secs(2)).map(|(index,_)|index);
        let view = &mut island.view;
        view.width.step(w, dt, !island.closing);
        view.height.step(h, dt, !island.closing);
        view.energy *= (-4. * dt).exp();
        let ease = |value: &mut f32, target: f32, speed: f32| {
            *value += (target - *value) * (1. - (-speed * dt).exp());
        };
        let voice = &self.island_ai.voice;
        ease(&mut view.scroll, island.scroll, 24.);
        let working = island.page == Page::Code && self.island_ai.code.sessions.current().is_some_and(|s| s.working);
        ease(&mut view.thinking, f32::from(busy || voice.transcribing || working), 6.);
        ease(&mut view.level, voice.level, 14.);
        ease(&mut view.mic, f32::from(voice.mic), 14.);
        ease(&mut view.sound, f32::from(!voice.muted), 14.);
        for (value, button) in view.hover.iter_mut().zip([Button::Code, Button::History, Button::Mic, Button::Volume]) {
            ease(value, f32::from(island.hover == Some(button)), 16.);
        }
        if voice.playing() {
            // The blob talks along with the answer.
            let beat = (view.phase * 7.).sin() * (view.phase * 3.1).sin();
            view.energy = view.energy.max(0.35 + 0.35 * beat.abs());
        }
        view.energy = view.energy.max(view.level);
        view.phase += dt * (1. + 1.2 * view.energy + 2.6 * view.thinking);
        let settled = view.width.settled(w) && view.height.settled(h);
        if island.closing && !compact && settled {
            self.island = None;
            return None;
        }

        let scale = island.scale.max(1.);
        let (pw, ph) = (
            (WIDTH as f64 * scale).round() as i32,
            (HEIGHT as f64 * scale).round() as i32,
        );
        let need = (pw * ph * 4) as usize;
        if island.pool.as_ref().is_none_or(|p| p.len() < need) {
            island.pool = SlotPool::new(need * 2, &self.shm).ok();
        }
        let retry = Some(Duration::from_millis(100));
        let Some(pool) = island.pool.as_mut() else { return retry };
        let Ok((buffer, bytes)) = pool.create_buffer(pw, ph, pw * 4, wl_shm::Format::Argb8888)
        else {
            return retry;
        };
        // SlotPool aligns each ARGB pixel to four bytes.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<u32>(), bytes.len() / 4)
        };
        let code_hint = if island.page == Page::Code { self.island_ai.code.hint() } else { String::new() };
        let hint = if let Some(notice) = &island.notice {
            notice.as_str()
        } else if island.page == Page::Code && !voice.listening() && !voice.transcribing {
            &code_hint
        } else if busy {
            if island.question.is_empty() { "Thinking…" } else { &island.question }
        } else if voice.transcribing {
            "Transcribing…"
        } else if voice.listening() {
            "Listening…"
        } else if island.answer.is_empty() {
            "Ask Aether anything…"
        } else {
            "Ask a follow-up…"
        };
        let mut cv = Canvas::with_scale(pixels, pw, ph, scale as f32);
        cv.clear(Color::TRANSPARENT);
        if compact && view.width.value < 200. {
            let search = island.question.to_ascii_lowercase();
            let mut status = match (speaking, busy) {
                (true, _) => answer::Status::Speaking,
                (_, true) => answer::Status::Busy,
                _ => answer::Status::Ready,
            };
            let label = if speaking { if voice.playing() { "Speaking" } else { "Loading" } }
                else if !busy && !island.unread && let Some(notice) = claude {
                    let (label, own) = code::label(notice);
                    status = own;
                    label
                }
                else if !busy { "Reply ready" }
                else if self.island_ai.speak_next { "Will speak" }
                else if ["search", "find", "look up", "read http"].iter().any(|word| search.contains(word)) { "Searching" }
                else { "Thinking" };
            answer::compact(&mut cv, &mut self.fonts, view, scale as f32, label, status);
        } else if let Some((power,start)) = island.power {
            draw_power(&mut cv, &mut self.fonts, view, power, start.elapsed(), scale as f32);
        } else {
            let answer = island.wrapped.get_or_insert_default();
            let page = island.page;
            let state = answer::State {
                scroll: view.scroll,
                top: page.top(),
                copied,
                hover: island.pointer.and_then(|at| answer.copy_at(view.scroll, page.top(), at)),
            };
            let history = &self.island_ai.history;
            let earlier = history::State {
                page,
                scroll: view.scroll,
                hover: island.pointer.and_then(|at| history::hit(page, history, view.scroll, at)),
                speaking: voice.subject(),
            };
            draw(
                &mut cv,
                &mut self.fonts,
                view,
                &island.input,
                answer, state,
                (history, earlier),
                island.focused,
                &hint,
                [voice.mic, !voice.muted],
                &mut self.svgs,
                scale as f32,
                dt,
            );
            if island.page == Page::Code {
                let (w, h) = (view.width.value, view.height.value);
                let open = ((w - REST.0) / (OPEN_WIDTH - REST.0)).clamp(0., 1.);
                let shown = smooth(0.35, 0.9, open) * smooth(25., 48., h);
                let left = (WIDTH as f32 - w) / 2. * scale as f32;
                self.island_ai.code.draw(&mut cv, &mut self.fonts, &mut self.svgs, view.scroll, island.pointer, copied, left, h, shown, scale as f32);
            }
        }

        let surf = island.layer.wl_surface();
        if let Some(viewport) = &island.viewport {
            viewport.set_destination(WIDTH, HEIGHT);
        }
        // Clicks beside the island reach the windows below it.
        let region = (w as i32, h as i32);
        if island.region != region
            && let Ok(input) = Region::new(&self.compositor)
        {
            input.add((WIDTH - region.0) / 2, 0, region.0, region.1);
            surf.set_input_region(Some(input.wl_region()));
            island.region = region;
        }
        surf.damage_buffer(0, 0, pw, ph);
        if buffer.attach_to(surf).is_err() {
            return retry;
        }
        island.compact_drawn = compact && !busy && !speaking && settled;
        if !island.compact_drawn {
            surf.frame(&self.qh, surf.clone());
            island.waiting = true;
        }
        island.layer.commit();
        Some(Duration::from_millis(250))
    }
}

/// Returns the visible part of the input and the caret position inside it.
fn visible<'a>(fonts: &mut Fonts, input: &'a Input, px: u16, width: i32) -> (&'a str, i32) {
    let mut start = 0;
    while fonts.measure(px, &input.text[start..input.cursor]).0 > width {
        start += input.text[start..].chars().next().map_or(1, char::len_utf8);
    }
    let mut end = input.text.len();
    while end > input.cursor && fonts.measure(px, &input.text[start..end]).0 > width {
        end = input.text[..end].char_indices().next_back().map_or(0, |(i, _)| i);
    }
    (&input.text[start..end], fonts.measure(px, &input.text[start..input.cursor]).0)
}

fn shorten(fonts: &mut Fonts, text: &str, px: u16, width: i32) -> String {
    if fonts.measure(px, text).0 <= width {
        return text.to_owned();
    }
    let mut short = text.to_owned();
    while short.pop().is_some() {
        let cut = format!("{}…", short.trim_end());
        if fonts.measure(px, &cut).0 <= width {
            return cut;
        }
    }
    String::new()
}

fn smooth(from: f32, to: f32, value: f32) -> f32 {
    let t = ((value - from) / (to - from)).clamp(0., 1.);
    t * t * (3. - 2. * t)
}

fn draw_power(cv: &mut Canvas<'_>, fonts: &mut Fonts, view: &View, power: Power, elapsed: Duration, s: f32) {
    let h = view.height.value;
    body(cv, WIDTH as f32 * s / 2., view.width.value * s, h * s, 25. * s);
    if h < 114. || view.width.value < 485. { return; }
    let at = |n: f32| (n*s).round() as i32;
    let center = WIDTH as f32 / 2.;
    let mut text = |cv: &mut Canvas<'_>, x: f32, y: f32, size: f32, label: &str, color| {
        let px = at(size) as u16;
        let left = at(x) - fonts.measure(px, label).0/2;
        fonts.draw(cv, left, at(y), px, color, label);
    };
    let white = Color::rgba(255,255,255,255);
    text(cv, center, 30., 18., &format!("{} this computer?", power.label()), white);
    let left = POWER_TIMEOUT.as_secs().saturating_sub(elapsed.as_secs());
    text(cv, center, 54., 14., &format!("Save your work first. Cancels in {left}s."), Color::rgba(185,185,194,255));
    for (x, label, color) in [(center - 222., "Cancel", Color::rgba(54,54,60,255)), (center + 8., power.label(), Color::rgba(205,48,57,255))] {
        cv.fill_rounded_rect(Rect::new(at(x), at(76.), at(214.), at(36.)), 18.*s, color);
        text(cv, x+107., 99., 15., label, white);
    }
}

#[allow(clippy::too_many_arguments)]
fn draw(
    cv: &mut Canvas<'_>,
    fonts: &mut Fonts,
    view: &mut View,
    input: &Input,
    answer: &answer::Layout,
    state: answer::State,
    (history, earlier): (&History, history::State),
    focused: bool,
    hint: &str,
    [mic, sound]: [bool; 2],
    svgs: &mut SvgCache,
    s: f32,
    dt: f32,
) {
    let (w, h) = (view.width.value.max(0.), view.height.value.max(0.));
    let center = cv.w as f32 / 2.;
    let open = ((w - REST.0) / (OPEN_WIDTH - REST.0)).clamp(0., 1.);
    let radius = (11. + 15. * open).min(h / 2.);
    body(cv, center, w * s, h * s, radius * s);

    let shown = smooth(0.35, 0.9, open) * smooth(25., 48., h);
    if shown <= 0. {
        return;
    }
    let left = center - w * s / 2.;
    let edge = center + w * s / 2.;
    let middle = INPUT_HEIGHT * s / 2.;
    blob(cv, left + 33. * s, middle, 13. * s * (0.4 + 0.6 * shown), shown, view, false);

    let fade = |alpha: f32| Color::rgba(255, 255, 255, (255. * alpha * shown) as u8);
    let px = (16. * s).round().clamp(8., 256.) as u16;
    // The text follows the blob and slides into place.
    let x = (left + (TEXT_X + 14. * (1. - shown)) * s).round() as i32;
    let buttons = if view.code { INPUT_RIGHT } else { INPUT_RIGHT - (CODE - HISTORY) };
    let width = ((edge - buttons * s) as i32 - x).max(0);
    let baseline = (middle + fonts.cap_height(px) / 2.).round() as i32;
    let (text, caret) = visible(fonts, input, px, width);
    if text.is_empty() {
        // The question breathes while Ferron thinks.
        let pulse = 0.12 * (view.phase * 1.6).sin() * view.thinking;
        let alpha = 0.42 + 0.16 * view.thinking + pulse;
        let hint = shorten(fonts, hint, px, width - (5. * s) as i32);
        // Leave room for the caret.
        fonts.draw(cv, x + (5. * s) as i32, baseline, px, fade(alpha), &hint);
    } else {
        fonts.draw(cv, x, baseline, px, fade(1.), text);
    }
    let target = caret as f32 / s;
    let at = view.caret.map_or(target, |at| at + (target - at) * (1. - (-28. * dt).exp()));
    view.caret = Some(at);
    if focused {
        let blink = 0.55 + 0.45 * (view.phase * 4.5).cos();
        let alpha = blink.max(view.energy).min(1.);
        cv.fill_rounded_rect(
            Rect::new(
                x + (at * s).round() as i32,
                (middle - 10. * s).round() as i32,
                (2. * s).round().max(1.) as i32,
                (20. * s).round() as i32,
            ),
            s,
            Color::rgba(140, 150, 255, (255. * alpha * shown) as u8),
        );
    }

    let icons = [
        (CODE, CODE_ICON, 0., view.hover[0]),
        (HISTORY, HISTORY_ICON, 0., view.hover[1]),
        (MIC, if mic { MIC_ICON } else { MIC_OFF_ICON }, view.mic, view.hover[2]),
        (VOLUME, if sound { VOLUME_ICON } else { MUTED_ICON }, 0., view.hover[3]),
    ];
    for (i, (offset, icon, active, hover)) in icons.into_iter().enumerate() {
        if i == 0 && !view.code {
            continue;
        }
        let on = match i {
            0 => f32::from(earlier.page == Page::Code),
            1 => f32::from(matches!(earlier.page, Page::List | Page::Entry(_))),
            2 => view.mic,
            _ => view.sound,
        };
        let cx = edge - offset * s;
        let circle = |cv: &mut Canvas<'_>, radius: f32, color: Color| {
            let size = (radius * 2.).round() as i32;
            let at = |c: f32| (c - size as f32 / 2.).round() as i32;
            cv.fill_rounded_rect(Rect::new(at(cx), at(middle), size, size), radius, color);
        };
        let violet = |alpha: f32| Color::rgba(106, 92, 255, (255. * alpha * shown) as u8);
        if active > 0.01 {
            // The ring follows the voice.
            circle(cv, (BUTTON + 6. * view.level) * s, violet(0.35 * active));
            circle(cv, BUTTON * s, violet(active));
        }
        circle(cv, BUTTON * s, fade(0.06 + 0.10 * hover));
        let size = (18. * s).round() as i32;
        // The island is black, so darker means more transparent.
        let light = Color::rgb(0, 0, 0).lerp(Color::WHITE, (0.5 + 0.45 * on.max(hover)) * shown);
        let at = |c: f32| (c - size as f32 / 2.).round() as i32;
        if active < 0.5 || shown >= 1. {
            settings::draw_tinted_svg(cv, svgs, icon, at(cx), at(middle), size, light);
        }
    }

    if !matches!(earlier.page, Page::List | Page::Code) {
        answer::draw(cv, fonts, svgs, answer, state, left, h - state.top, shown, s);
    }
    history::draw(cv, fonts, svgs, history, earlier, left, h - INPUT_HEIGHT, shown, s);
}

/// Flat against the top of the screen, with fractional edges so slow movement stays smooth.
fn body(cv: &mut Canvas<'_>, center: f32, w: f32, h: f32, r: f32) {
    const SAMPLES: usize = 4;
    for y in 0..(h.ceil() as i32).min(cv.h) {
        let mut spans = [(0., 0.); SAMPLES];
        for (i, span) in spans.iter_mut().enumerate() {
            let sample = y as f32 + (i as f32 + 0.5) / SAMPLES as f32;
            if sample < h {
                let dy = (sample - (h - r)).max(0.);
                let half = w / 2. - r + (r * r - dy * dy).max(0.).sqrt();
                *span = (center - half, center + half);
            }
        }
        let min = spans.iter().map(|s| s.0).filter(|x| *x > 0.).fold(center, f32::min);
        let (x0, x1) = (min.floor().max(0.) as i32, (2. * center - min).ceil() as i32);
        for x in x0..x1.min(cv.w) {
            let cov: f32 = spans
                .iter()
                .map(|(a, b)| (b.min(x as f32 + 1.) - a.max(x as f32)).clamp(0., 1.))
                .sum();
            cv.blend_cov_f(x, y, Color::rgb(0, 0, 0), cov / SAMPLES as f32);
        }
    }
}

/// The listening blob: a soft shape whose outline and colors flow.
fn blob(cv: &mut Canvas<'_>, cx: f32, cy: f32, size: f32, alpha: f32, view: &View, ready: bool) {
    let t = view.phase;
    let wobble = 0.13 + 0.10 * view.energy + 0.05 * view.thinking;
    let size = size * (1. + 0.05 * (t * 2.3).sin() + 0.08 * view.energy);
    let reach = size * 1.9;
    let (cyan, violet, pink) = if ready {
        (Color::rgb(126,255,196), Color::rgb(34,203,121), Color::rgb(9,148,94))
    } else { (
        Color::rgb(54, 214, 255),
        Color::rgb(106, 92, 255),
        Color::rgb(255, 79, 163),
    ) };
    for y in (cy - reach).floor() as i32..=(cy + reach).ceil() as i32 {
        for x in (cx - reach).floor() as i32..=(cx + reach).ceil() as i32 {
            if x < 0 || y < 0 || x >= cv.w || y >= cv.h {
                continue;
            }
            let (dx, dy) = (x as f32 + 0.5 - cx, y as f32 + 0.5 - cy);
            let distance = dx.hypot(dy);
            if distance > reach {
                continue;
            }
            let angle = dy.atan2(dx);
            let edge = size
                * (1.
                    + wobble
                        * (0.5 * (2. * angle + t * 1.3).sin()
                            + 0.35 * (3. * angle - t * 1.9).sin()
                            + 0.15 * (5. * angle + t * 2.7).sin()));
            let (u, v) = (dx / size, dy / size);
            let flow = 0.5 + 0.5 * (u * 1.6 + v * 1.1 + t * 1.1 + (v * 2.2 - t * 0.8).sin()).sin();
            let color = if flow < 0.5 {
                cyan.lerp(violet, flow * 2.)
            } else {
                violet.lerp(pink, flow * 2. - 1.)
            };
            let fill = (edge - distance + 0.5).clamp(0., 1.);
            let outside = ((distance - edge) / (reach - edge).max(1.)).clamp(0., 1.);
            let glow = (0.34 + 0.2 * view.energy) * (1. - outside).powi(3);
            cv.blend_cov_f(x, y, color, (fill + (1. - fill) * glow) * alpha);
            let shine = (1. - ((u + 0.32).hypot(v + 0.38) / 0.75)).clamp(0., 1.);
            if fill > 0. && shine > 0. {
                cv.blend_cov_f(x, y, Color::WHITE, 0.6 * shine * shine * fill * alpha);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Input {
        let mut input = Input::default();
        input.insert(text);
        input
    }

    #[test]
    fn springs_open_and_close_without_jumps() {
        for (from, to, bouncy) in [(120., 520., true), (520., 620., true), (120., 620., true), (620., 120., false)] {
            for dt in [1. / 144., 1. / 60., 0.05] {
                let mut spring = Spring { value: from, velocity: 0. };
                let mut time = 0.;
                while !spring.settled(to) {
                    spring.step(to, dt, bouncy);
                    time += dt;
                    assert!(time < 1.2, "never settled");
                    // The overshoot has to fit the surface and never undershoot the bar's island.
                    assert!((110.0..=WIDTH as f32).contains(&spring.value));
                }
            }
        }
    }

    #[test]
    fn editing_respects_characters_and_words() {
        let mut input = typed("open é\n🦀 now");
        assert_eq!(input.text, "open é🦀 now");
        input.cursor = input.word_left();
        input.cursor = input.left();
        input.delete(input.left(), input.cursor);
        assert_eq!(input.text, "open é now");
        input.delete(input.word_left(), input.cursor);
        assert_eq!((input.text.as_str(), input.cursor), ("open  now", 5));
        assert!(!input.insert("\u{1b}") && !input.insert(&"x".repeat(MAX_INPUT)));
        input.cursor = 0;
        assert_eq!((input.left(), input.word_left()), (0, 0));
    }

    #[test]
    fn pastes_one_line_that_waits_for_enter() {
        let mut input = typed("search for ");
        input.paste("rust\n  traits\t🦀\n");
        assert_eq!((input.text.as_str(), input.pasted), ("search for rust traits 🦀", true));
        input.paste(&"é".repeat(MAX_INPUT));
        assert!(input.text.len() <= MAX_INPUT && input.text.len() > MAX_INPUT - 2);
        let (ctrl, shift) = (Modifiers { ctrl: true, ..Default::default() }, Modifiers { shift: true, ..Default::default() });
        assert!(is_paste(Keysym::v, &ctrl) && is_paste(Keysym::V, &ctrl) && is_paste(Keysym::Insert, &shift));
        assert!(!is_paste(Keysym::v, &Modifiers::default()) && !is_paste(Keysym::c, &ctrl));
        assert!(!is_paste(Keysym::v, &Modifiers { ctrl: true, logo: true, ..Default::default() }));
    }

    #[test]
    fn live_speech_replaces_itself_and_keeps_typed_text() {
        let mut input = Input::default();
        for text in ["open", "open fire", "Open Firefox."] {
            input.dictate(text);
        }
        assert_eq!((input.text.as_str(), input.typed()), ("Open Firefox.", false));
        input.dictate("");
        assert!(input.text.is_empty());

        let mut input = typed("search for");
        input.dictate("rust");
        input.dictate("Rust traits");
        assert_eq!((input.text.as_str(), input.typed()), ("search for Rust traits", true));
        // A second sentence is added behind the first one.
        input.heard = None;
        input.dictate("today");
        assert_eq!(input.text, "search for Rust traits today");
    }

    #[test]
    fn long_text_stays_inside_the_island() {
        let mut fonts = Fonts::new();
        let text = format!("First words here.\n\n\n{} {}", "word ".repeat(60), "x".repeat(300));
        let lines: Vec<_> = answer::layout(&mut fonts, &text, 430).rows.iter().map(answer::Row::text).collect();
        assert!(lines.iter().all(|l| fonts.measure(14, l).0 <= 430));
        assert_eq!(lines[0], "First words here.");
        assert!(lines.iter().all(|l| !l.is_empty()));
        assert!(answer::layout(&mut fonts, " \n ", 430).rows.is_empty());

        let mut input = typed(&"héllo ".repeat(80));
        for cursor in [input.text.len(), 0] {
            input.cursor = cursor;
            let (text, caret) = visible(&mut fonts, &input, 16, 400);
            assert!(!text.is_empty() && (0..=400).contains(&caret));
            assert!(fonts.measure(16, text).0 <= 400);
        }
    }

    #[test]
    fn power_needs_explicit_timely_click() {
        assert_eq!(power_click(WIDTH as f64 / 2. + 120., 90., Duration::ZERO), None);
        assert_eq!(power_click(WIDTH as f64 / 2. + 120., 90., POWER_TIMEOUT), None);
        assert_eq!(power_click(WIDTH as f64 / 2. + 120., 30., Duration::from_secs(1)), None);
        assert_eq!(power_click(WIDTH as f64 / 2. - 120., 90., Duration::from_secs(1)), Some(false));
        assert_eq!(power_click(WIDTH as f64 / 2. + 120., 90., Duration::from_secs(1)), Some(true));
    }
    #[test]
    fn buttons_have_their_own_targets() {
        let right = (WIDTH as f32 + OPEN_WIDTH) as f64 / 2.;
        let middle = INPUT_HEIGHT as f64 / 2.;
        let wide = (WIDTH as f32 + code::CODE_WIDTH) as f64 / 2.;
        assert_eq!(super::button_at(Page::Code, true, wide - VOLUME as f64, middle), Some(Button::Volume));
        assert_eq!(super::button_at(Page::Answer, false, right - CODE as f64, middle), None);
        let button_at = |x, y| super::button_at(Page::Answer, true, x, y);
        assert_eq!(button_at(right - CODE as f64, middle), Some(Button::Code));
        assert_eq!(button_at(right - HISTORY as f64, middle), Some(Button::History));
        assert_eq!(button_at(right - MIC as f64, middle), Some(Button::Mic));
        assert_eq!(button_at(right - VOLUME as f64, middle), Some(Button::Volume));
        assert_eq!(button_at(right - INPUT_RIGHT as f64, middle), None);
        assert_eq!(button_at(right - MIC as f64, middle + 30.), None);
        let mut fonts = Fonts::new();
        let short = shorten(&mut fonts, &"long question ".repeat(20), 16, 200);
        assert!(short.ends_with('…') && fonts.measure(16, &short).0 <= 200);
    }

    /// Set FERRON_PANEL_PREVIEW to a directory to look at the frames.
    #[test]
    fn draws_every_stage_of_opening() {
        let mut fonts = Fonts::new();
        let answer = answer::layout(&mut fonts, "To build a Docker image from the `Dockerfile` in the current directory, run `docker build -t your-image-name .`. Replace `your-image-name` with your desired tag.", 432);
        assert_eq!(answer.cards.iter().map(|c| c.code.as_str()).collect::<Vec<_>>(), ["docker build -t your-image-name ."]);
        let formatted = answer::layout(&mut fonts, "**Key characteristics:**\n- **Memory safety** without garbage collection via ownership, borrowing, and lifetimes checked at compile time\n- **Zero-cost abstractions** compile to efficient machine code", 432);
        let code = answer::layout(&mut fonts, "There is no single \"the docker command\", `docker` is the CLI entry point for dozens of subcommands.\n\n## Container Lifecycle\n```bash\n# Create & start a container (pulls image if missing)\ndocker run -d -p 8080:80 --name my-app nginx\n\n# List running containers\ndocker ps\n\n# Stop and remove\ndocker stop my-app\ndocker rm my-app\n```\n1. **Images** come from `docker pull nginx` or a build\n2. Logs: `docker logs -f my-app`\n\n```\ndocker system prune\n```", 472);
        let none = answer::Layout::default();
        let mut history = History::default();
        history.add("What is a tiling window manager?", "It arranges windows side by side, so nothing overlaps.", false);
        history.add("How do I list running containers?", "Use `docker ps`.", false);
        let id = history.add("How many emails did I get today?", "You received 20 emails today. 20 unread, 0 important.", false);
        for (name, w, h, text, busy) in [
            ("1-rest", 120., 25., "", false),
            ("2-opening", 330., 46., "Ask Aether anything…", false),
            ("3-open", 520., 58., "Listening…", false),
            ("4-thinking", 520., 58., "What is Rust?", true),
            ("6-format", 520., INPUT_HEIGHT + formatted.view(), "Ask a follow-up…", false),
            ("5-answer", 520., INPUT_HEIGHT + answer.view(), "Ask a follow-up…", false),
            ("7-code", 520., INPUT_HEIGHT + code.view(), "Ask a follow-up…", false),
            ("8-scrolled", 520., INPUT_HEIGHT + code.view(), "Ask a follow-up…", false),
            ("a-history", 520., INPUT_HEIGHT + history::STRIP + history.view(), "Ask a follow-up…", false),
            ("b-entry", 520., INPUT_HEIGHT + history::STRIP + formatted.view(), "Ask a follow-up…", false),
            ("9-growing", 520., INPUT_HEIGHT + 150., "Ask a follow-up…", false),
        ] {
            let s = 2;
            let (pw, ph) = (WIDTH * s, HEIGHT * s);
            let mut pixels = vec![0; (pw * ph) as usize];
            let mut view = View::still((w, h));
            view.phase = 1.7;
            view.thinking = f32::from(busy);
            let mic = name == "3-open";
            view.mic = f32::from(mic);
            view.sound = f32::from(!busy);
            view.level = 0.6 * view.mic;
            let lines = match name {
                "5-answer" => &answer,
                "6-format" | "b-entry" => &formatted,
                "7-code" | "8-scrolled" | "9-growing" => &code,
                _ => &none,
            };
            let page = match name {
                "a-history" => Page::List,
                "b-entry" => Page::Entry(id),
                _ => Page::Answer,
            };
            let earlier = history::State { page, scroll: 0., hover: Some(Hit::Open(id - 1)), speaking: Some(id) };
            let mut state = match name {
                "7-code" => answer::State { hover: Some(0), ..Default::default() },
                "8-scrolled" => answer::State { scroll: lines.hidden().min(125.), copied: Some(0), ..Default::default() },
                _ => Default::default(),
            };
            state.top = page.top();
            draw(&mut Canvas::with_scale(&mut pixels, pw, ph, s as f32), &mut fonts, &mut view,
                &Input::default(), lines, state, (&history, earlier), true, text, [mic, !busy], &mut SvgCache::default(),
                s as f32, 0.016);
            let alpha = |x: i32, y: i32| pixels[(y * pw + x) as usize] >> 24;
            let (left, bottom) = ((WIDTH - w as i32) / 2 * s, h as i32 * s);
            assert_eq!(alpha(left, 0), 255);
            assert_eq!(alpha(left - 1, 0), 0);
            assert_eq!(alpha(left, bottom - 1), 0);
            assert_eq!(alpha(pw / 2, bottom - 1), 255);
            assert_eq!(alpha(pw / 2, bottom), 0);
            // Nothing spills past the shape.
            assert!((0..ph).all(|y| (0..left).all(|x| alpha(x, y) == 0)));
            let colored = pixels.iter().any(|p| (p & 0xff) > ((p >> 16) & 0xff) + 12);
            assert_eq!(colored, name != "1-rest");
            if let Ok(dir) = std::env::var("FERRON_PANEL_PREVIEW") {
                image::RgbImage::from_fn(pw as u32, ph as u32, |x, y| {
                    let [a, r, g, b] = pixels[(y * pw as u32 + x) as usize].to_be_bytes();
                    let over = |c: u8, bg: u32| (c as u32 + bg * (255 - a as u32) / 255).min(255) as u8;
                    image::Rgb([over(r, 92), over(g, 120), over(b, 150)])
                })
                .save(std::path::Path::new(&dir).join(format!("{name}.png")))
                .unwrap();
            }
        }
    }
}
