//! Drawing. Only the rows on screen are visited.

use ferron_ui::font::Fonts;
use ferron_ui::gfx::{Canvas, Rect};

use crate::model::{Browser, TextField};
use crate::theme::Palette;

// Logical pixels.
pub const ROW: i32 = 30;
const HEADER: i32 = 44;
const FOOTER: i32 = 28;
const PAD: i32 = 16;

pub fn rows_on_screen(height: i32) -> usize {
    ((height - HEADER - FOOTER).max(0) / ROW) as usize
}

pub fn row_at(y: i32, scroll: f64) -> Option<usize> {
    (y >= HEADER).then(|| scroll as usize + ((y - HEADER) / ROW) as usize)
}

/// Shortens `text` with an ellipsis until it fits in `max` pixels.
fn fit(fonts: &mut Fonts, px: u16, text: &str, max: i32) -> String {
    if fonts.measure(px, text).0 <= max {
        return text.to_owned();
    }
    let mut budget = max - fonts.measure(px, "…").0;
    let mut out = String::new();
    let mut buf = [0; 4];
    for c in text.chars() {
        budget -= fonts.measure(px, c.encode_utf8(&mut buf)).0;
        if budget < 0 {
            break;
        }
        out.push(c);
    }
    out.push('…');
    out
}

/// What the window shows on top of the folder itself.
pub struct Overlay<'a> {
    pub rename: Option<&'a TextField>,
    /// A progress or result line, and whether it is an error.
    pub notice: Option<(&'a str, bool)>,
}

pub fn draw(
    cv: &mut Canvas<'_>,
    fonts: &mut Fonts,
    b: &Browser,
    over: &Overlay,
    colors: &Palette,
    first: usize,
    scale: i32,
) {
    let s = |v: i32| v * scale;
    let px = s(14) as u16;
    let small = s(12) as u16;
    let (w, h) = (cv.w, cv.h);
    cv.clear(colors.base);

    // Header: the folder, or what has been typed.
    cv.fill_rect(Rect::new(0, 0, w, s(HEADER)), colors.bar);
    let list = Rect::new(0, s(HEADER), w, h - s(HEADER + FOOTER));
    cv.fill_rect(list, colors.panel);
    let dir = b.dir.display().to_string();
    let title = if b.query.is_empty() { &dir } else { &b.query };
    let title = fit(fonts, px, title, w - s(2 * PAD));
    fonts.draw(cv, s(PAD), s(27), px, colors.text, &title);
    if !b.query.is_empty() {
        // A drawn caret: not every font has a glyph for one.
        let x = s(PAD + 1) + fonts.measure(px, &title).0;
        cv.fill_rect(Rect::new(x, s(14), s(1), s(17)), colors.text);
    }

    for (line, index) in (first..b.len()).enumerate() {
        let y = s(HEADER + ROW * line as i32);
        if y >= h - s(FOOTER) {
            break;
        }
        let Some(entry) = b.row(index) else { break };
        if index == b.selected {
            cv.fill_rounded_rect(
                Rect::new(s(6), y + s(1), w - s(12), s(ROW - 2)),
                s(6) as f32,
                colors.selected,
            );
        }
        if entry.is_dir {
            cv.fill_rect(Rect::new(s(PAD), y + s(8), s(7), s(3)), colors.folder);
            cv.fill_rounded_rect(Rect::new(s(PAD), y + s(10), s(17), s(12)), s(2) as f32, colors.folder);
        } else {
            cv.stroke_rounded_rect(
                Rect::new(s(PAD + 2), y + s(7), s(13), s(16)),
                s(2) as f32,
                s(1) as f32,
                colors.dim,
            );
        }
        let x = s(PAD + 28);
        match over.rename.filter(|_| index == b.selected) {
            Some(field) => {
                cv.fill_rect(Rect::new(x - s(4), y + s(3), w - x - s(8), s(ROW - 6)), colors.field);
                fonts.draw(cv, x, y + s(20), px, colors.text, &field.text);
                let caret = x + fonts.measure(px, &field.text[..field.caret]).0;
                cv.fill_rect(Rect::new(caret, y + s(7), s(1), s(16)), colors.text);
            }
            None => {
                let name = fit(fonts, px, &entry.label, w - s(PAD * 2 + 28));
                fonts.draw(cv, x, y + s(20), px, colors.text, &name);
            }
        }
    }

    if b.len() == 0 {
        let what = if b.loading() {
            "Loading…"
        } else if b.query.is_empty() {
            "Empty folder"
        } else {
            "No matches"
        };
        fonts.draw(cv, s(PAD), s(HEADER + 24), px, colors.dim, what);
    }

    // Footer: a notice, an error, or the count and where a filtered view is.
    cv.fill_rect(Rect::new(0, h - s(FOOTER), w, s(FOOTER)), colors.bar);
    let count = b.len();
    let (color, status) = if let Some((text, error)) = over.notice {
        (if error { colors.error } else { colors.text }, text.to_owned())
    } else if let Some(e) = &b.error {
        (colors.error, e.clone())
    } else if b.loading() {
        (colors.dim, "Loading…".to_owned())
    } else if b.query.is_empty() {
        (colors.dim, format!("{count} {}", if count == 1 { "item" } else { "items" }))
    } else {
        let noun = if count == 1 { "match" } else { "matches" };
        (colors.dim, format!("{count} {noun} in {dir}"))
    };
    let status = fit(fonts, small, &status, w - s(2 * PAD));
    fonts.draw(cv, s(PAD), h - s(10), small, color, &status);
}
