//! Earlier answers of this session. They are never written to disk.
use super::answer::{MAX_VIEW, SIDE, fade, scrollbar, window};
use super::*;

/// The title bar of the history pages.
pub(super) const STRIP: f32 = 42.;
const ROW: f32 = 52.;
const PAD: f32 = 6.;
const LIMIT: usize = 50;
const BACK_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="white" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d="M14.5 5.5 8 12l6.5 6.5"/></svg>"#;
const STOP_ICON: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="white"><rect x="6.5" y="6.5" width="11" height="11" rx="2.5"/></svg>"#;

#[derive(Clone, Debug)]
pub(super) struct Entry {
    pub id: u64,
    pub question: String,
    pub answer: String,
    time: String,
    preview: String,
}

/// The newest answer is always known. Commands such as "open Firefox" stay out of the list.
#[derive(Default)]
pub(super) struct History {
    next: u64,
    pub latest: Option<Entry>,
    pub list: Vec<Entry>,
}

impl History {
    pub fn add(&mut self, question: &str, answer: &str, command: bool) -> u64 {
        self.next += 1;
        let preview = answer.replace(['*', '`', '#'], "");
        let entry = Entry {
            id: self.next,
            question: if question.is_empty() {
                "Question".into()
            } else {
                question.to_owned()
            },
            answer: answer.to_owned(),
            time: chrono::Local::now().format("%H:%M").to_string(),
            preview: preview
                .split_whitespace()
                .take(24)
                .collect::<Vec<_>>()
                .join(" "),
        };
        if !command {
            // Newest first.
            self.list.insert(0, entry.clone());
            self.list.truncate(LIMIT);
        }
        self.latest = Some(entry);
        self.next
    }

    pub fn find(&self, id: u64) -> Option<&Entry> {
        self.list.iter().chain(&self.latest).find(|e| e.id == id)
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    fn height(&self) -> f32 {
        self.list.len().max(1) as f32 * ROW + 2. * PAD
    }

    pub fn view(&self) -> f32 {
        self.height().min(MAX_VIEW)
    }

    pub fn hidden(&self) -> f32 {
        self.height() - self.view()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Answer,
    List,
    Entry(u64),
}

impl Page {
    /// Where the content below the input starts.
    pub fn top(self) -> f32 {
        INPUT_HEIGHT + if self == Self::Answer { 0. } else { STRIP }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Hit {
    Back,
    Clear,
    Open(u64),
    Speak(u64),
}

/// Finds what is at this point of the surface.
pub(super) fn hit(page: Page, history: &History, scroll: f32, (x, y): (f64, f64)) -> Option<Hit> {
    let (x, y) = (
        x as f32 - (WIDTH as f32 - OPEN_WIDTH) / 2.,
        y as f32 - INPUT_HEIGHT,
    );
    if page == Page::Answer || !(12.0..OPEN_WIDTH - 12.).contains(&x) || y < 0. {
        return None;
    }
    if y < STRIP {
        let right = x > OPEN_WIDTH - SIDE - 76.;
        return match page {
            Page::Entry(id) if right => Some(Hit::Speak(id)),
            Page::List if right && !history.list.is_empty() => Some(Hit::Clear),
            _ if x < SIDE + 220. => Some(Hit::Back),
            _ => None,
        };
    }
    if page != Page::List || y - STRIP >= history.view() {
        return None;
    }
    let row = (y - STRIP - PAD + scroll) / ROW;
    let entry = (row >= 0.)
        .then(|| history.list.get(row as usize))
        .flatten()?;
    Some(if x > OPEN_WIDTH - SIDE - 46. {
        Hit::Speak(entry.id)
    } else {
        Hit::Open(entry.id)
    })
}

/// What the history pages show right now.
#[derive(Clone, Copy, Default)]
pub(super) struct State {
    pub page: Page,
    pub scroll: f32,
    pub hover: Option<Hit>,
    /// The entry that is being read aloud.
    pub speaking: Option<u64>,
}

/// Draws the title bar, and the list if it is open. `height` is the visible part below the input.
#[allow(clippy::too_many_arguments)]
pub(super) fn draw(
    cv: &mut Canvas<'_>,
    fonts: &mut Fonts,
    svgs: &mut SvgCache,
    history: &History,
    state: State,
    left: f32,
    height: f32,
    shown: f32,
    s: f32,
) {
    if state.page == Page::Answer || shown <= 0. {
        return;
    }
    let at = |v: f32| (v * s).round() as i32;
    let x0 = (left + SIDE * s).round() as i32;
    let width = at(OPEN_WIDTH - 2. * SIDE);
    let white = |alpha: f32| Color::rgba(255, 255, 255, (255. * alpha * shown) as u8);
    // Icons cannot be transparent, and the island is black.
    let light = |alpha: f32| Color::BLACK.lerp(Color::WHITE, alpha * shown);
    let px = |size: f32| (size * s).round().clamp(8., 256.) as u16;

    if state.page == Page::List
        && let Some(mut cv) = window(cv, state.page.top(), height - STRIP, s)
    {
        let cv = &mut cv;
        if history.list.is_empty() {
            let label = "Answers from this session appear here.";
            let size = fonts.measure(px(13.), label).0;
            fonts.draw(
                cv,
                x0 + (width - size) / 2,
                at(PAD + ROW / 2. + 4.),
                px(13.),
                white(0.45),
                label,
            );
        }
        for (i, entry) in history.list.iter().enumerate() {
            let y = at(PAD + i as f32 * ROW - state.scroll);
            if y >= cv.h || y + at(ROW) <= 0 {
                continue;
            }
            let speaks = state.speaking == Some(entry.id);
            let over =
                matches!(state.hover, Some(Hit::Open(id) | Hit::Speak(id)) if id == entry.id);
            if over || speaks {
                let row = Rect::new(x0 - at(10.), y + at(1.), width + at(20.), at(ROW - 2.));
                cv.fill_rounded_rect(row, 12. * s, white(if over { 0.09 } else { 0.05 }));
            }
            let room = width - at(48.);
            let title = shorten(fonts, &entry.question, px(14.), room);
            fonts.draw(cv, x0, y + at(22.), px(14.), white(0.94), &title);
            let detail = format!("{}  ·  {}", entry.time, entry.preview);
            let detail = shorten(fonts, &detail, px(12.), room);
            fonts.draw(cv, x0, y + at(40.), px(12.), white(0.45), &detail);
            speaker(
                cv,
                svgs,
                x0 + width - at(14.),
                y + at(ROW / 2.),
                speaks,
                state.hover == Some(Hit::Speak(entry.id)),
                shown,
                s,
            );
        }
        fade(cv, 0, (state.scroll * s).min(12. * s), false);
        fade(
            cv,
            cv.h,
            if history.hidden() > state.scroll + 1. {
                14. * s
            } else {
                1.
            },
            true,
        );
        if height - STRIP > history.view() - 10. {
            scrollbar(
                cv,
                x0 + width + at(13.),
                history.view(),
                history.height(),
                state.scroll,
                s,
            );
        }
    }

    let Some(mut cv) = window(cv, INPUT_HEIGHT, height.min(STRIP), s) else {
        return;
    };
    let cv = &mut cv;
    let middle = at(STRIP / 2.);
    let baseline =
        |fonts: &Fonts, size: f32| middle + (fonts.cap_height(px(size)) / 2.).round() as i32;
    let back = if state.hover == Some(Hit::Back) {
        1.
    } else {
        0.6
    };
    settings::draw_tinted_svg(
        cv,
        svgs,
        BACK_ICON,
        x0 - at(5.),
        middle - at(9.),
        at(18.),
        light(back),
    );
    let title = match state.page {
        Page::Entry(id) => history.find(id).map_or("", |e| e.question.as_str()),
        _ => "History",
    };
    let y = baseline(fonts, 15.);
    let title = shorten(fonts, title, px(15.), width - at(110.));
    fonts.draw_styled(cv, x0 + at(18.), y, true, px(15.), white(1.), &title);
    match state.page {
        Page::Entry(id) => {
            let speaks = state.speaking == Some(id);
            let over = state.hover == Some(Hit::Speak(id));
            let label = if speaks { "Stop" } else { "Speak" };
            let size = fonts.measure(px(12.), label).0;
            let button = size + at(38.);
            let x = x0 + width - button;
            let color = if speaks {
                Color::rgba(106, 92, 255, (255. * shown) as u8)
            } else {
                white(if over { 0.2 } else { 0.11 })
            };
            cv.fill_rounded_rect(
                Rect::new(x, middle - at(13.), button, at(26.)),
                13. * s,
                color,
            );
            let icon = if speaks { STOP_ICON } else { VOLUME_ICON };
            settings::draw_tinted_svg(
                cv,
                svgs,
                icon,
                x + at(10.),
                middle - at(7.),
                at(14.),
                light(0.95),
            );
            let y = baseline(fonts, 12.);
            fonts.draw(cv, x + at(28.), y, px(12.), white(0.95), label);
        }
        _ if !history.list.is_empty() => {
            let size = fonts.measure(px(12.), "Clear").0;
            let y = baseline(fonts, 12.);
            let alpha = if state.hover == Some(Hit::Clear) {
                1.
            } else {
                0.5
            };
            fonts.draw(cv, x0 + width - size, y, px(12.), white(alpha), "Clear");
        }
        _ => {}
    }
    cv.fill_rect(
        Rect::new(x0, 0, width, s.round().max(1.) as i32),
        white(0.09),
    );
}

#[allow(clippy::too_many_arguments)]
fn speaker(
    cv: &mut Canvas<'_>,
    svgs: &mut SvgCache,
    cx: i32,
    cy: i32,
    speaks: bool,
    over: bool,
    shown: f32,
    s: f32,
) {
    let at = |v: f32| (v * s).round() as i32;
    let alpha = |a: f32| (255. * a * shown) as u8;
    let color = if speaks {
        Color::rgba(106, 92, 255, alpha(1.))
    } else {
        Color::rgba(255, 255, 255, alpha(if over { 0.2 } else { 0.07 }))
    };
    cv.fill_rounded_rect(
        Rect::new(cx - at(14.), cy - at(14.), at(28.), at(28.)),
        14. * s,
        color,
    );
    let icon = if speaks { STOP_ICON } else { VOLUME_ICON };
    let light = if speaks || over { 1. } else { 0.7 };
    settings::draw_tinted_svg(
        cv,
        svgs,
        icon,
        cx - at(7.5),
        cy - at(7.5),
        at(15.),
        Color::BLACK.lerp(Color::WHITE, light * shown),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_newest_answers_and_skips_commands() {
        let mut history = History::default();
        for i in 0..60 {
            history.add(&format!("Question {i}"), "**Answer** with `code`", false);
        }
        assert_eq!(
            (history.list.len(), history.list[0].question.as_str()),
            (LIMIT, "Question 59")
        );
        assert_eq!(history.list[0].preview, "Answer with code");
        let id = history.add("open firefox", "Opening Firefox.", true);
        assert_eq!(history.list[0].question, "Question 59");
        assert_eq!(history.find(id).unwrap().answer, "Opening Firefox.");
        history.clear();
        assert!(history.list.is_empty() && history.latest.is_some());
    }

    #[test]
    fn every_button_has_its_own_target() {
        let mut history = History::default();
        let old = history.add("old", "a", false);
        let new = history.add("new", "b", false);
        let edge = (WIDTH as f32 - OPEN_WIDTH) / 2.;
        let at = |x: f32, y: f32| ((edge + x) as f64, (INPUT_HEIGHT + y) as f64);
        let list = |x, y| hit(Page::List, &history, 0., at(x, y));
        assert_eq!(list(30., 20.), Some(Hit::Back));
        assert_eq!(list(OPEN_WIDTH - 30., 20.), Some(Hit::Clear));
        assert_eq!(list(100., STRIP + PAD + 10.), Some(Hit::Open(new)));
        assert_eq!(
            list(OPEN_WIDTH - 38., STRIP + PAD + ROW + 10.),
            Some(Hit::Speak(old))
        );
        assert_eq!(list(100., STRIP + PAD + 2. * ROW + 2.), None);
        assert_eq!(list(100., -10.), None);
        assert_eq!(
            hit(Page::Entry(old), &history, 0., at(OPEN_WIDTH - 40., 20.)),
            Some(Hit::Speak(old))
        );
        assert_eq!(hit(Page::Entry(old), &history, 0., at(100., 200.)), None);
        assert_eq!(hit(Page::Answer, &history, 0., at(30., 20.)), None);
    }
}
