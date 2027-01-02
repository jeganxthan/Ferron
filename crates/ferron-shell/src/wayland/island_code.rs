//! The Claude Code page of the island: a tab for every session, its conversation, and a picker
//! for the folder of a new one.
use super::answer::{self, SIDE, fade, scrollbar, window};
use super::history::{BACK_ICON, STRIP};
use super::sessions::{self, Chat, Message, Notice, Sessions, ago, short};
use super::*;

pub(super) const TOP: f32 = INPUT_HEIGHT + STRIP;
pub(super) const CODE_WIDTH: f32 = 620.;
pub(super) const TEXT_WIDTH: i32 = (CODE_WIDTH - 2. * SIDE) as i32;
/// The conversation scrolls once it is taller than this.
const VIEW: f32 = 430.;
const ROW: f32 = 46.;
const PAD: f32 = 6.;
/// Height of the yes or no bar, and of the note below the folders.
const BAR: f32 = 50.;
const FOOT: f32 = 34.;
const EMPTY: f32 = 62.;
/// The page while the plugin is missing.
const MISSING: f32 = 104.;
const CLOSE_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2.6" stroke-linecap="round"><path d="M7 7l10 10M17 7 7 17"/></svg>"#;
const NEXT_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M9.5 5.5 16 12l-6.5 6.5"/></svg>"#;
const ADD_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2.2" stroke-linecap="round"><path d="M12 5.5v13M5.5 12h13"/></svg>"#;
const FOLDER_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M3.5 7.5a2 2 0 0 1 2-2h4l2 2.5h7a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/></svg>"#;
const CHAT_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round"><path d="M6 4.5h12a2.5 2.5 0 0 1 2.5 2.5v7.5A2.5 2.5 0 0 1 18 17h-6.5L7 20.5V17H6a2.5 2.5 0 0 1-2.5-2.5V7A2.5 2.5 0 0 1 6 4.5zM8 9h8M8 12.5h5"/></svg>"#;
const VIOLET: Color = Color::rgb(106, 92, 255);
const AMBER: Color = Color::rgb(255, 200, 92);
const GREEN: Color = Color::rgb(110, 231, 160);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Tab(usize),
    Close(u64),
    Add,
    Stop,
    /// Shows or leaves the earlier chats.
    Chats,
    /// A folder or chat of the list.
    Row(usize),
    Install,
    Deny,
    Allow,
    Always,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Session,
    /// Choosing a folder for a new session.
    Folders,
    /// Choosing a chat to continue.
    Chats,
}

enum Found {
    Folder(PathBuf),
    Chat(Chat),
}

pub(super) struct Code {
    pub sessions: Sessions,
    mode: Mode,
    found: Vec<Found>,
    /// What `found` was looked up for.
    asked: Option<(String, Mode, usize)>,
    pick: usize,
    /// Where things were drawn: left, top, right, bottom.
    targets: Vec<([f32; 4], Hit)>,
}

impl Code {
    pub fn new(tx: Sender<Message>) -> Self {
        Self { sessions: Sessions::new(tx), mode: Mode::Session, found: Vec::new(), asked: None, pick: 0, targets: Vec::new() }
    }

    fn mode(&self) -> Mode {
        if self.mode == Mode::Session && self.sessions.list.is_empty() { Mode::Folders } else { self.mode }
    }

    /// No session is on screen.
    pub fn picking(&self) -> bool {
        self.missing() || self.mode() != Mode::Session
    }

    fn missing(&self) -> bool {
        self.sessions.plugin.is_none()
    }

    pub fn open_page(&mut self) {
        self.sessions.find_plugin();
        if !self.missing() {
            self.sessions.load();
            self.choose(Mode::Folders);
            self.mode = Mode::Session;
        }
    }

    fn choose(&mut self, mode: Mode) {
        self.mode = mode;
        self.pick = 0;
        self.asked = None;
        match mode {
            Mode::Session => {}
            Mode::Folders => self.sessions.find_folders(),
            Mode::Chats => self.sessions.find_chats(),
        }
    }

    /// Brings everything up to date with the input before it is shown.
    pub fn prepare(&mut self, fonts: &mut Fonts, input: &str) {
        if self.missing() {
            return;
        }
        if self.picking() {
            let chats = self.sessions.chats.as_deref();
            let (mode, count) = (self.mode(), chats.map_or(0, |c| c.len() + 1));
            let asked = (input.to_owned(), mode, if mode == Mode::Chats { count } else { self.sessions.known.len() });
            if self.asked.as_ref() != Some(&asked) {
                self.found = if mode == Mode::Chats {
                    sessions::matching_chats(input, chats.unwrap_or_default()).into_iter().map(Found::Chat).collect()
                } else {
                    sessions::matching(input, &self.sessions.known).into_iter().map(Found::Folder).collect()
                };
                self.pick = 0;
                self.asked = Some(asked);
            }
            return;
        }
        self.sessions.read_earlier();
        if let Some(session) = self.sessions.current_mut() {
            session.unread = false;
            session.prepare(fonts);
            session.layout.limit = Some(if session.ask().is_some() { VIEW - BAR } else { VIEW });
        }
    }

    fn list_height(&self) -> f32 {
        self.found.len().max(1) as f32 * ROW + 2. * PAD
    }

    fn list_view(&self) -> f32 {
        self.list_height().min(VIEW - FOOT)
    }

    /// The height of the content below the tabs.
    pub fn view(&self) -> f32 {
        if self.missing() {
            return MISSING;
        }
        if self.picking() {
            return self.list_view() + FOOT;
        }
        let Some(session) = self.sessions.current() else { return EMPTY };
        let text = if session.is_empty() { EMPTY } else { session.layout.view() };
        text + if session.ask().is_some() { BAR } else { 0. }
    }

    pub fn hidden(&self) -> f32 {
        if self.missing() {
            return 0.;
        }
        if self.picking() { self.list_height() - self.list_view() } else { self.sessions.current().map_or(0., |s| s.layout.hidden()) }
    }

    pub fn hit(&self, (x, y): (f64, f64)) -> Option<Hit> {
        let (x, y) = (x as f32, y as f32);
        // What was drawn last is on top.
        self.targets.iter().rev().find(|([l, t, r, b], _)| (*l..*r).contains(&x) && (*t..*b).contains(&y)).map(|(_, hit)| *hit)
    }

    pub fn hint(&self) -> String {
        if self.missing() {
            return "Claude Code is not added yet".into();
        }
        if self.picking() {
            return if self.mode() == Mode::Chats { "Search earlier chats…" } else { "Find a folder, or type ~/path…" }.into();
        }
        let Some(session) = self.sessions.current() else { return String::new() };
        let name = self.sessions.name(self.sessions.active);
        if session.ask().is_some() {
            "Enter allows it. Or say what to do…".into()
        } else if session.working {
            format!("Claude is working in {name}…")
        } else {
            format!("Ask Claude in {name}…")
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        cv: &mut Canvas<'_>,
        fonts: &mut Fonts,
        svgs: &mut SvgCache,
        scroll: f32,
        pointer: Option<(f64, f64)>,
        copied: Option<usize>,
        left: f32,
        height: f32,
        shown: f32,
        s: f32,
    ) {
        let hover = pointer.and_then(|at| self.hit(at));
        self.targets.clear();
        if shown <= 0. {
            return;
        }
        let asks = !self.picking() && self.sessions.current().is_some_and(|c| c.ask().is_some());
        let foot = if self.picking() { FOOT } else if asks { BAR } else { 0. };
        // Content grows with the island, and the bar stays at its lower edge.
        let room = height - TOP - foot;
        let look = Look { left: left / s + SIDE, width: CODE_WIDTH - 2. * SIDE, shown, s, hover };
        if self.missing() {
            return self.install(cv, fonts, room + foot, look);
        }
        if self.picking() {
            self.choices(cv, fonts, svgs, scroll, room, look);
        } else if let Some(session) = self.sessions.current() {
            if session.is_empty() {
                if let Some(mut cv) = window(cv, TOP, room, s) {
                    let text = if session.loading() {
                        "Opening your earlier chat…".to_owned()
                    } else {
                        format!("Claude Code works in {}. Ask it to explain, fix or build something.", short(&session.folder))
                    };
                    let text = shorten(fonts, &text, look.px(13.), look.at(look.width));
                    look.center(&mut cv, fonts, EMPTY / 2., 13., 0.5, &text);
                }
            } else {
                let state = answer::State {
                    scroll,
                    top: TOP,
                    copied,
                    hover: pointer.and_then(|at| session.layout.copy_at(scroll, TOP, at)),
                };
                answer::draw(cv, fonts, svgs, &session.layout, state, left, room, shown, s);
            }
            if asks {
                self.question(cv, fonts, height, look);
            }
        }
        self.tabs(cv, fonts, svgs, height, look);
    }

    fn tabs(&mut self, cv: &mut Canvas<'_>, fonts: &mut Fonts, svgs: &mut SvgCache, height: f32, look: Look) {
        let Some(mut cv) = window(cv, INPUT_HEIGHT, (height - INPUT_HEIGHT).min(STRIP), look.s) else { return };
        let cv = &mut cv;
        let middle = STRIP / 2. - 2.;
        let mut right = look.left + look.width;
        let picking = self.picking();
        let chats = self.mode() == Mode::Chats;
        let wide = look.measure(fonts, 12., "Chats") + 42.;
        right -= wide;
        let over = look.hover == Some(Hit::Chats);
        look.pill(cv, [right, middle - 13., wide, 26.], Color::WHITE, if chats { 0.17 } else if over { 0.14 } else { 0.06 });
        look.icon(cv, svgs, CHAT_ICON, right + 18., middle, 14., if chats || over { 1. } else { 0.65 });
        look.text(cv, fonts, right + 30., middle, 12., if chats || over { 1. } else { 0.65 }, "Chats");
        self.targets.push(([right, INPUT_HEIGHT, right + wide, INPUT_HEIGHT + STRIP], Hit::Chats));
        right -= 8.;
        if !picking && self.sessions.current().is_some_and(|c| c.working) {
            let wide = look.measure(fonts, 12., "Stop") + 24.;
            right -= wide;
            let over = look.hover == Some(Hit::Stop);
            look.pill(cv, [right, middle - 13., wide, 26.], Color::rgb(205, 48, 57), if over { 1. } else { 0.75 });
            look.text(cv, fonts, right + 12., middle, 12., 1., "Stop");
            self.targets.push(([right, INPUT_HEIGHT, right + wide, INPUT_HEIGHT + STRIP], Hit::Stop));
            right -= 8.;
        }
        // Room for the plus.
        right -= 30.;
        let active = self.sessions.active;
        let chips: Vec<(String, f32)> = (0..self.sessions.list.len())
            .map(|i| {
                let name = self.sessions.name(i);
                let name = shorten(fonts, &name, look.px(12.), look.at(112.));
                let close = if i == active && !picking { 20. } else { 0. };
                let wide = look.measure(fonts, 12., &name) + 33. + close;
                (name, wide)
            })
            .collect();
        // Earlier tabs make room until the open one fits.
        let fits = |first: usize, right: f32| look.left + chips[first..=active].iter().map(|c| c.1 + 6.).sum::<f32>() <= right;
        let all = look.left + chips.iter().map(|c| c.1 + 6.).sum::<f32>() <= right;
        let mut x = look.left;
        if !all {
            // Arrows lead to the tabs that have no room.
            right -= 44.;
        }
        let first = if all { 0 } else { (0..active).find(|i| fits(*i, right)).unwrap_or(active) };
        let mut arrow = |cv: &mut Canvas<'_>, x: f32, icon, index| {
            let over = look.hover == Some(Hit::Tab(index));
            look.icon(cv, svgs, icon, x + 9., middle, 16., if over { 1. } else { 0.6 });
            self.targets.push(([x - 2., INPUT_HEIGHT, x + 20., INPUT_HEIGHT + STRIP], Hit::Tab(index)));
        };
        if first > 0 {
            arrow(cv, x, BACK_ICON, first - 1);
            x += 22.;
            right += 22.;
        }
        let mut last = first;
        let mut end = x;
        for (_, wide) in &chips[first..] {
            if end + wide > right {
                break;
            }
            end += wide + 6.;
            last += 1;
        }
        if last < chips.len() {
            arrow(cv, end, NEXT_ICON, last);
        }
        for (i, (name, wide)) in chips.iter().enumerate().take(last).skip(first) {
            let session = &self.sessions.list[i];
            let on = i == active && !picking;
            let over = look.hover == Some(Hit::Tab(i));
            look.pill(cv, [x, middle - 13., *wide, 26.], Color::WHITE, if on { 0.17 } else if over { 0.11 } else { 0.06 });
            let dot = match () {
                _ if session.ask().is_some() => AMBER,
                _ if session.working => VIOLET,
                _ if session.unread => GREEN,
                _ => Color::rgb(110, 110, 120),
            };
            look.pill(cv, [x + 11., middle - 3.5, 7., 7.], dot, 1.);
            look.text(cv, fonts, x + 24., middle, 12., if on { 1. } else { 0.65 }, name);
            self.targets.push(([x, INPUT_HEIGHT, x + wide, INPUT_HEIGHT + STRIP], Hit::Tab(i)));
            if on {
                let hit = Hit::Close(session.key);
                let at = x + wide - 15.;
                look.icon(cv, svgs, CLOSE_ICON, at, middle, 13., if look.hover == Some(hit) { 1. } else { 0.5 });
                self.targets.push(([at - 9., INPUT_HEIGHT, at + 13., INPUT_HEIGHT + STRIP], hit));
            }
            x += wide + 6.;
        }
        if last < chips.len() {
            x += 22.;
        }
        if chips.is_empty() {
            look.bold(cv, fonts, x, middle, 15., "Claude Code");
        } else {
            let over = look.hover == Some(Hit::Add);
            look.pill(cv, [x, middle - 13., 26., 26.], Color::WHITE, if picking && !chats { 0.17 } else if over { 0.14 } else { 0.06 });
            look.icon(cv, svgs, ADD_ICON, x + 13., middle, 14., if over || picking && !chats { 1. } else { 0.65 });
            self.targets.push(([x, INPUT_HEIGHT, x + 28., INPUT_HEIGHT + STRIP], Hit::Add));
        }
        cv.fill_rect(Rect::new(look.at(look.left), 0, look.at(look.width), look.s.round().max(1.) as i32), look.white(0.09));
    }

    fn install(&mut self, cv: &mut Canvas<'_>, fonts: &mut Fonts, height: f32, look: Look) {
        let Some(mut cv) = window(cv, INPUT_HEIGHT, height + STRIP, look.s) else { return };
        let cv = &mut cv;
        look.center(cv, fonts, 40., 15., 1., "Run Claude Code in the Dynamic Island");
        look.center(cv, fonts, 64., 13., 0.5, "Install the Claude Code plugin in Settings, then open this again.");
        let wide = look.measure(fonts, 13., "Browse plugins") + 34.;
        let x = look.left + (look.width - wide) / 2.;
        let over = look.hover == Some(Hit::Install);
        look.pill(cv, [x, 90., wide, 32.], if over { VIOLET.lerp(Color::WHITE, 0.15) } else { VIOLET }, 1.);
        look.center(cv, fonts, 106., 13., 1., "Browse plugins");
        self.targets.push(([x, INPUT_HEIGHT + 90., x + wide, INPUT_HEIGHT + 122.], Hit::Install));
        cv.fill_rect(Rect::new(look.at(look.left), 0, look.at(look.width), look.s.round().max(1.) as i32), look.white(0.09));
    }

    fn choices(&mut self, cv: &mut Canvas<'_>, fonts: &mut Fonts, svgs: &mut SvgCache, scroll: f32, room: f32, look: Look) {
        if let Some(mut cv) = window(cv, TOP, room, look.s) {
            let cv = &mut cv;
            if self.found.is_empty() {
                let text = match (self.mode(), &self.sessions.chats) {
                    (Mode::Chats, None) => "Looking for chats…",
                    (Mode::Chats, Some(_)) => "No chat found.",
                    _ => "No folder found. You can also type a path, such as ~/projects/app.",
                };
                look.center(cv, fonts, PAD + ROW / 2., 13., 0.5, text);
            }
            for (i, found) in self.found.iter().enumerate() {
                let y = PAD + i as f32 * ROW - scroll;
                if y >= room || y + ROW <= 0. {
                    continue;
                }
                let hit = Hit::Row(i);
                let picked = i == self.pick;
                if picked || look.hover == Some(hit) {
                    let area = Rect::new(look.at(look.left - 10.), look.at(y + 1.), look.at(look.width + 20.), look.at(ROW - 2.));
                    cv.fill_rounded_rect(area, 12. * look.s, look.white(if picked { 0.12 } else { 0.07 }));
                }
                let name = |folder: &PathBuf| folder.file_name().map_or_else(|| short(folder), |n| n.to_string_lossy().into_owned());
                let (icon, title, detail) = match found {
                    Found::Folder(folder) => (FOLDER_ICON, name(folder), short(folder)),
                    Found::Chat(chat) => (CHAT_ICON, chat.title.clone(), format!("{}  ·  {}", name(&chat.folder), ago(chat.time))),
                };
                look.icon(cv, svgs, icon, look.left + 9., y + ROW / 2., 18., if picked { 0.95 } else { 0.55 });
                let wide = look.at(look.width - 40.);
                let title = shorten(fonts, &title, look.px(14.), wide);
                look.text(cv, fonts, look.left + 30., y + 15., 14., 0.94, &title);
                let detail = shorten(fonts, &detail, look.px(12.), wide);
                look.text(cv, fonts, look.left + 30., y + 32., 12., 0.45, &detail);
                let (top, bottom) = ((TOP + y).max(TOP), (TOP + y + ROW).min(TOP + room));
                self.targets.push(([look.left - 10., top, look.left + look.width + 10., bottom], hit));
            }
            fade(cv, 0, (scroll * look.s).min(12. * look.s), false);
            if self.list_height() - self.list_view() > scroll + 1. {
                fade(cv, cv.h, 14. * look.s, true);
            }
            if room > self.list_view() - 10. {
                scrollbar(cv, look.at(look.left + look.width + 13.), self.list_view(), self.list_height(), scroll, look.s);
            }
        }
        if let Some(mut cv) = window(cv, TOP + room, FOOT, look.s) {
            let text = if self.mode() == Mode::Chats {
                "Chats from the island and from your terminal. Enter continues one."
            } else {
                "Only choose folders you trust. Their Claude settings and hooks run too."
            };
            look.center(&mut cv, fonts, FOOT / 2. - 3., 12., 0.45, text);
        }
    }

    fn question(&mut self, cv: &mut Canvas<'_>, fonts: &mut Fonts, height: f32, look: Look) {
        let Some(ask) = self.sessions.current().and_then(|s| s.ask()) else { return };
        let Some(mut cv) = window(cv, height - BAR, BAR, look.s) else { return };
        let cv = &mut cv;
        let middle = BAR / 2. - 4.;
        let mut right = look.left + look.width;
        let buttons = [
            (Some(Hit::Allow), "Allow", VIOLET, 1.),
            (ask.always.as_ref().map(|_| Hit::Always), "Always", Color::WHITE, 0.14),
            (Some(Hit::Deny), "Deny", Color::WHITE, 0.14),
        ];
        for (hit, label, color, alpha) in buttons {
            let Some(hit) = hit else { continue };
            let alpha: f32 = alpha;
            let wide = look.measure(fonts, 13., label) + 30.;
            right -= wide;
            let over = look.hover == Some(hit);
            let (color, alpha) = if over { (color.lerp(Color::WHITE, 0.15), alpha + 0.1) } else { (color, alpha) };
            look.pill(cv, [right, middle - 15., wide, 30.], color, alpha.min(1.));
            look.text(cv, fonts, right + 15., middle, 13., 1., label);
            self.targets.push(([right, height - BAR, right + wide, height], hit));
            right -= 8.;
        }
        let title = shorten(fonts, &ask.title(), look.px(14.), look.at(right - look.left - 8.));
        look.bold(cv, fonts, look.left, middle, 14., &title);
    }
}

/// Sizes and colors for one frame. Positions are in points from the left edge of the surface.
#[derive(Clone, Copy)]
struct Look {
    left: f32,
    width: f32,
    shown: f32,
    s: f32,
    hover: Option<Hit>,
}

impl Look {
    fn at(&self, v: f32) -> i32 {
        (v * self.s).round() as i32
    }
    fn px(&self, size: f32) -> u16 {
        (size * self.s).round().clamp(8., 256.) as u16
    }
    fn white(&self, alpha: f32) -> Color {
        Color::rgba(255, 255, 255, (255. * alpha * self.shown) as u8)
    }
    fn measure(&self, fonts: &mut Fonts, size: f32, text: &str) -> f32 {
        fonts.measure(self.px(size), text).0 as f32 / self.s
    }
    fn baseline(&self, fonts: &Fonts, middle: f32, size: f32) -> i32 {
        self.at(middle) + (fonts.cap_height(self.px(size)) / 2.).round() as i32
    }
    #[allow(clippy::too_many_arguments)]
    fn text(&self, cv: &mut Canvas<'_>, fonts: &mut Fonts, x: f32, middle: f32, size: f32, alpha: f32, text: &str) {
        let y = self.baseline(fonts, middle, size);
        fonts.draw(cv, self.at(x), y, self.px(size), self.white(alpha), text);
    }
    fn bold(&self, cv: &mut Canvas<'_>, fonts: &mut Fonts, x: f32, middle: f32, size: f32, text: &str) {
        let y = self.baseline(fonts, middle, size);
        fonts.draw_styled(cv, self.at(x), y, true, self.px(size), self.white(1.), text);
    }
    fn center(&self, cv: &mut Canvas<'_>, fonts: &mut Fonts, middle: f32, size: f32, alpha: f32, text: &str) {
        let x = self.left + (self.width - self.measure(fonts, size, text)) / 2.;
        self.text(cv, fonts, x, middle, size, alpha, text);
    }
    fn pill(&self, cv: &mut Canvas<'_>, [x, y, w, h]: [f32; 4], color: Color, alpha: f32) {
        let color = color.alpha((255. * alpha * self.shown) as u8);
        cv.fill_rounded_rect(Rect::new(self.at(x), self.at(y), self.at(w), self.at(h)), h / 2. * self.s, color);
    }
    /// Icons cannot be transparent, and the island is black.
    #[allow(clippy::too_many_arguments)]
    fn icon(&self, cv: &mut Canvas<'_>, svgs: &mut SvgCache, icon: &'static str, x: f32, y: f32, size: f32, light: f32) {
        let color = Color::BLACK.lerp(Color::WHITE, light * self.shown);
        settings::draw_tinted_svg(cv, svgs, icon, self.at(x - size / 2.), self.at(y - size / 2.), self.at(size), color);
    }
}

pub(in crate::wayland) fn install(handle: &calloop::LoopHandle<'_, ShellApp>, messages: channel::Channel<Message>) {
    handle
        .insert_source(messages, |event, _, app| {
            let ChannelEvent::Msg(message) = event else { return };
            let seen = app.island.as_ref().is_some_and(|i| !i.closing && i.page == Page::Code) && !app.island_ai.code.picking();
            app.island_ai.code.sessions.receive(message, seen);
            if let Some(island) = app.island.as_mut() {
                island.compact_drawn = false;
            }
        })
        .expect("register Claude Code sessions");
}

impl ShellApp {
    /// The shortcut: shows the page, or closes the island if it is open there.
    pub(super) fn toggle_code(&mut self) {
        let open = self.island.as_ref().is_some_and(|i| !i.closing && i.page == Page::Code);
        if self.ai == Placement::Hidden || self.island.as_ref().is_some_and(|i| i.power.is_some()) {
            return;
        }
        if open {
            return self.close_island();
        }
        self.open_island(None);
        self.show_code("");
    }

    /// Goes to the page. `folder` is looked for right away.
    pub(super) fn show_code(&mut self, folder: &str) {
        let code = &mut self.island_ai.code;
        code.open_page();
        code.sessions.go_to_news();
        if !folder.is_empty() && !code.missing() {
            code.choose(Mode::Folders);
        }
        let Some(island) = self.island.as_mut() else { return };
        island.show(Page::Code, String::new());
        island.view.code = !code.missing();
        let draft = code.sessions.current().filter(|_| !code.picking()).map(|s| s.draft.clone());
        island.set_input(if folder.is_empty() { draft.unwrap_or_default() } else { folder.into() });
        if let Some(session) = code.sessions.current_mut() {
            session.stick = true;
        }
    }

    /// Keeps what was typed for the session it was typed in.
    pub(super) fn leave_code(&mut self) {
        let Some(island) = self.island.as_mut().filter(|i| i.page == Page::Code) else { return };
        let text = std::mem::take(&mut island.input).text;
        let code = &mut self.island_ai.code;
        if !code.picking() && let Some(session) = code.sessions.current_mut() {
            session.draft = text;
        }
    }

    fn go_to_tab(&mut self, index: usize) {
        self.leave_code();
        let code = &mut self.island_ai.code;
        if index >= code.sessions.list.len() {
            return;
        }
        code.mode = Mode::Session;
        code.sessions.active = index;
        let session = &mut code.sessions.list[index];
        session.stick = true;
        let draft = std::mem::take(&mut session.draft);
        if let Some(island) = self.island.as_mut() {
            island.show(Page::Code, String::new());
            island.set_input(draft);
        }
    }

    pub(super) fn code_click(&mut self, hit: Hit) {
        let result = match hit {
            Hit::Tab(index) => {
                self.go_to_tab(index);
                Ok(())
            }
            Hit::Add => {
                self.leave_code();
                self.code_choose(Mode::Folders);
                Ok(())
            }
            Hit::Chats if self.island_ai.code.mode() == Mode::Chats => {
                self.code_back();
                Ok(())
            }
            Hit::Chats => {
                self.leave_code();
                self.code_choose(Mode::Chats);
                Ok(())
            }
            Hit::Install => {
                self.close_island();
                crate::bar::global_menu::trigger_action(crate::bar::global_menu::MenuAction::IpcSpawn(vec!["ferron-settings".into(), "--ai".into()]));
                Ok(())
            }
            Hit::Close(key) => {
                let result = self.island_ai.code.sessions.close(key);
                if result.is_ok() {
                    if let Some(island) = self.island.as_mut() {
                        island.input = Input::default();
                    }
                    let active = self.island_ai.code.sessions.active;
                    self.show_tab_after_close(active);
                }
                result
            }
            Hit::Row(index) => {
                self.island_ai.code.pick = index;
                self.open_choice()
            }
            Hit::Stop => {
                self.island_ai.code.sessions.stop();
                Ok(())
            }
            Hit::Deny => {
                self.island_ai.code.sessions.decide(false, Err(""));
                Ok(())
            }
            Hit::Allow | Hit::Always => {
                self.island_ai.code.sessions.decide(hit == Hit::Always, Ok(()));
                Ok(())
            }
        };
        self.code_result(result);
    }

    fn code_choose(&mut self, mode: Mode) {
        self.island_ai.code.choose(mode);
        if let Some(island) = self.island.as_mut() {
            island.show(Page::Code, String::new());
            island.input = Input::default();
        }
    }

    /// Leaves the lists.
    fn code_back(&mut self) {
        let sessions = &self.island_ai.code.sessions;
        if sessions.list.is_empty() {
            self.code_choose(Mode::Folders);
        } else {
            self.go_to_tab(sessions.active);
        }
    }

    fn show_tab_after_close(&mut self, active: usize) {
        if self.island_ai.code.sessions.list.is_empty() {
            return self.code_choose(Mode::Folders);
        }
        let draft = std::mem::take(&mut self.island_ai.code.sessions.list[active].draft);
        if let Some(island) = self.island.as_mut() {
            island.show(Page::Code, String::new());
            island.set_input(draft);
        }
    }

    fn code_result(&mut self, result: Result<(), &'static str>) {
        if let (Err(error), Some(island)) = (result, self.island.as_mut()) {
            island.notice = Some(error.into());
        }
    }

    fn open_choice(&mut self) -> Result<(), &'static str> {
        let code = &mut self.island_ai.code;
        match code.found.get(code.pick) {
            Some(Found::Folder(folder)) => code.sessions.open(folder)?,
            Some(Found::Chat(chat)) => code.sessions.resume(chat)?,
            None => return Err("Choose one from the list."),
        }
        code.mode = Mode::Session;
        if let Some(session) = code.sessions.current_mut() {
            session.stick = true;
        }
        if let Some(island) = self.island.as_mut() {
            island.show(Page::Code, String::new());
            island.input = Input::default();
        }
        Ok(())
    }

    /// Enter on this page.
    pub(super) fn submit_code(&mut self) {
        // The live text of the microphone is taken as it is.
        self.island_ai.voice.stop_listening();
        let Some(island) = self.island.as_mut() else { return };
        island.input.heard = None;
        island.held = None;
        island.notice = None;
        let text = island.input.text.trim().to_owned();
        if self.island_ai.code.missing() {
            return self.code_click(Hit::Install);
        }
        if self.island_ai.code.picking() {
            let result = self.open_choice();
            return self.code_result(result);
        }
        let sessions = &mut self.island_ai.code.sessions;
        let Some(session) = sessions.current_mut() else { return };
        let asked = session.ask().is_some();
        if text.is_empty() {
            if asked {
                sessions.decide(false, Ok(()));
            }
            return;
        }
        let full = expand(&text, &session.pastes);
        let result = if asked {
            sessions.decide(false, Err(&full));
            Ok(())
        } else {
            sessions.send(&text, &full)
        };
        if result.is_ok() {
            if let Some(session) = self.island_ai.code.sessions.current_mut() {
                session.pastes.clear();
            }
            if let Some(island) = self.island.as_mut() {
                island.input = Input::default();
            }
        }
        self.code_result(result);
    }

    /// Returns whether the key has a meaning of its own on this page.
    pub(super) fn code_key(&mut self, event: &KeyEvent) -> bool {
        let Some(island) = self.island.as_mut().filter(|i| i.page == Page::Code) else { return false };
        let ctrl = island.modifiers.ctrl && !island.modifiers.alt && !island.modifiers.logo;
        let code = &mut self.island_ai.code;
        if code.missing() {
            return false;
        }
        let (count, active) = (code.sessions.list.len(), code.sessions.active);
        match event.keysym {
            Keysym::Escape if code.mode == Mode::Chats || code.mode == Mode::Folders && count > 0 => self.code_back(),
            Keysym::Up | Keysym::Down if code.picking() => {
                let last = code.found.len().saturating_sub(1);
                code.pick = if event.keysym == Keysym::Up { code.pick.saturating_sub(1) } else { (code.pick + 1).min(last) };
                // Keep the chosen row in view.
                let top = PAD + code.pick as f32 * ROW;
                let low = (top + ROW + PAD - code.list_view()).max(0.);
                island.scroll = island.scroll.clamp(low.min(code.hidden()), (top - PAD).max(low));
            }
            Keysym::Tab if !ctrl && code.picking() => {
                if let Some(Found::Folder(folder)) = code.found.get(code.pick) {
                    island.set_input(format!("{}/", short(folder).trim_end_matches('/')));
                }
            }
            Keysym::Tab if ctrl && count > 0 => self.go_to_tab((active + 1) % count),
            Keysym::ISO_Left_Tab if ctrl && count > 0 => self.go_to_tab((active + count - 1) % count),
            Keysym::t if ctrl => self.code_click(Hit::Add),
            Keysym::r if ctrl => self.code_click(Hit::Chats),
            Keysym::c if ctrl => self.code_click(Hit::Stop),
            key if ctrl && (Keysym::_1.raw()..=Keysym::_9.raw()).contains(&key.raw()) => {
                let index = (key.raw() - Keysym::_1.raw()) as usize;
                if index < count {
                    self.go_to_tab(index);
                }
            }
            _ => return false,
        }
        true
    }
}

/// Long or many lines are kept aside, and the input shows a short name for them.
pub(super) fn set_aside(text: &str, pastes: &mut Vec<String>) -> Option<String> {
    let text = text.trim_end();
    let lines = text.lines().count();
    (lines > 1 || text.len() > 400).then(|| {
        pastes.push(text.to_owned());
        format!("[Pasted text {}, {lines} {}]", pastes.len(), if lines == 1 { "line" } else { "lines" })
    })
}

fn expand(text: &str, pastes: &[String]) -> String {
    let mut out = String::new();
    let mut rest = text;
    // One pass, so nothing inside a pasted text is replaced again.
    while let Some(at) = rest.find("[Pasted text ") {
        let (before, tail) = rest.split_at(at);
        out.push_str(before);
        let number = tail["[Pasted text ".len()..].split_once(", ").and_then(|(n, after)| Some((n.parse::<usize>().ok()?, after.split_once(']')?.1)));
        match number.and_then(|(n, after)| Some((pastes.get(n.checked_sub(1)?)?, after))) {
            Some((paste, after)) => {
                out.push_str(&format!("\n{paste}\n"));
                rest = after;
            }
            None => {
                out.push_str("[Pasted text ");
                rest = &tail["[Pasted text ".len()..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_owned()
}

/// The pill of the closed island.
pub(super) fn label(notice: Notice) -> (&'static str, answer::Status) {
    match notice {
        Notice::Asks => ("Claude asks", answer::Status::Asks),
        Notice::Done => ("Claude done", answer::Status::Ready),
        Notice::Working => ("Claude", answer::Status::Busy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::sessions::Event;
    use serde_json::json;

    fn code() -> Code {
        let mut sessions = Sessions::test();
        sessions.plugin = Some(PathBuf::new());
        Code { sessions, mode: Mode::Session, found: Vec::new(), asked: None, pick: 0, targets: Vec::new() }
    }

    #[test]
    fn pasted_text_is_kept_aside() {
        let mut pastes = Vec::new();
        assert_eq!(set_aside("cargo test", &mut pastes), None);
        let name = set_aside("error[E1]\n  at a.rs\n", &mut pastes).unwrap();
        assert_eq!(name, "[Pasted text 1, 2 lines]");
        assert_eq!(set_aside("see [Pasted text 1, 2 lines]\nx", &mut pastes).unwrap(), "[Pasted text 2, 2 lines]");
        assert_eq!(expand(&format!("Fix {name} please"), &pastes), "Fix \nerror[E1]\n  at a.rs\n please");
        // A name inside a paste, or an unknown one, stays as it is.
        assert_eq!(expand("[Pasted text 2, 2 lines]", &pastes), "see [Pasted text 1, 2 lines]\nx");
        assert_eq!(expand("[Pasted text 9, 1 line] [Pasted text x", &pastes), "[Pasted text 9, 1 line] [Pasted text x");
    }

    /// Set FERRON_PANEL_PREVIEW to a directory to look at the frames.
    #[test]
    fn draws_every_state_with_its_targets() {
        let home = sessions::home();
        let ask = Sessions::event(json!({"type": "control_request", "request_id": "r", "request": {"subtype": "can_use_tool", "tool_name": "Bash", "input": {"command": "cargo test --workspace && git status"},
            "permission_suggestions": [{"type": "addRules", "behavior": "allow", "rules": [{"toolName": "Bash", "ruleContent": "cargo test:*"}]}]}}));
        for name in ["c1-folders", "c2-empty", "c3-working", "c4-asks", "c5-many", "c6-chats", "c7-install"] {
            let mut code = code();
            let mut fonts = Fonts::new();
            if name == "c7-install" {
                code.sessions.plugin = None;
            } else if name == "c1-folders" {
                code.sessions.known = ["aether", "ferron/ferron-browser", "ferron/ferron-ai-plugin", "projects/website"].map(|f| home.join(f)).into();
            } else {
                let busy = vec![
                    Event::Busy,
                    Event::Text("I'll look at the tests first.".into()),
                    Event::Tool("Read".into(), json!({"file_path": home.join("aether/src/main.rs")})),
                    Event::Tool("Bash".into(), json!({"command": "rg -n \"fn main\" --glob '*.rs' crates os packages and a rather long tail of words"})),
                    Event::Delta("The problem is in `main.rs`: the **loop** never ends.\n- It waits for a socket\n- Nothing closes it".into()),
                ];
                if name == "c5-many" {
                    for i in 0..7 {
                        code.sessions.play(&home.join(format!("project-number-{i}")), Vec::new());
                    }
                }
                code.sessions.play(&home.join("aether"), if name == "c2-empty" { Vec::new() } else { busy });
                if name == "c4-asks" {
                    code.sessions.receive_test(Event::Ask(match &ask { Event::Ask(a) => a.clone(), _ => unreachable!() }));
                }
                code.sessions.play(&home.join("ferron/ferron-browser"), vec![Event::Busy]);
                code.sessions.active = code.sessions.list.len() - 2;
            }
            if name == "c6-chats" {
                code.mode = Mode::Chats;
                let now = chrono::Utc::now().timestamp();
                let chat = |title: &str, folder: &str, age| Chat { id: String::new(), folder: home.join(folder), title: title.into(), time: now - age };
                code.sessions.chats = Some(vec![chat("Run Claude Code in the Dynamic Island", "aether", 240), chat("Fix the connection error on YouTube", "ferron/ferron-browser", 9000), chat("Add the Spotify plugin", "ferron/ferron-ai-plugin", 86400)]);
            }
            code.prepare(&mut fonts, "");
            code.sessions.list.iter().for_each(|s| assert!(!s.loading()));
            let s = 2;
            let (pw, ph) = (WIDTH * s, HEIGHT * s);
            let h = TOP + code.view();
            assert!(h <= HEIGHT as f32, "{name} {h}");
            let mut pixels = vec![0; (pw * ph) as usize];
            let mut view = View::still((CODE_WIDTH, h));
            view.code = name != "c7-install";
            let hint = code.hint();
            let scroll = code.hidden();
            let mut cv = Canvas::with_scale(&mut pixels, pw, ph, s as f32);
            let mut svgs = SvgCache::default();
            let history = History::default();
            let earlier = history::State { page: Page::Code, ..Default::default() };
            draw(&mut cv, &mut fonts, &mut view, &Input::default(), &answer::Layout::default(), Default::default(),
                (&history, earlier), true, &hint, [false, true], &mut svgs, s as f32, 0.016);
            code.draw(&mut cv, &mut fonts, &mut svgs, scroll, None, None, (WIDTH as f32 - CODE_WIDTH) / 2. * s as f32, h, 1., s as f32);
            let has = |hit: Hit| code.targets.iter().any(|(_, t)| *t == hit);
            let active = code.sessions.active;
            match name {
                "c1-folders" => assert!(has(Hit::Row(0)) && has(Hit::Row(3)) && !has(Hit::Add) && has(Hit::Chats)),
                "c6-chats" => assert!(has(Hit::Row(2)) && has(Hit::Chats) && has(Hit::Tab(0)) && !has(Hit::Stop)),
                "c7-install" => assert!(code.targets.len() == 1 && has(Hit::Install)),
                "c4-asks" => assert!(has(Hit::Allow) && has(Hit::Always) && has(Hit::Deny) && has(Hit::Stop)),
                "c5-many" => assert!(has(Hit::Tab(active)) && has(Hit::Tab(active + 1)) && has(Hit::Tab(0)) == has(Hit::Tab(1)) && has(Hit::Add)),
                _ => assert!(has(Hit::Tab(active)) && has(Hit::Add) && !has(Hit::Allow)),
            }
            // Everything can be clicked where it is drawn, inside the island.
            for ([l, t, r, b], hit) in &code.targets {
                assert!(*l >= 20. && *r <= (WIDTH - 20) as f32 && *t >= INPUT_HEIGHT && *b <= h + 0.5, "{name} {hit:?}");
                if !matches!(hit, Hit::Tab(_)) {
                    assert_eq!(code.hit((((l + r) / 2.) as f64, ((t + b) / 2.) as f64)), Some(*hit));
                }
            }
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
