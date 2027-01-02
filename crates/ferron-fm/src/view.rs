//! Drawing. Only the rows on screen are visited. Each clickable thing is
//! recorded as it is drawn, so clicks always match what is visible.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ferron_ui::font::Fonts;
use ferron_ui::gfx::{Canvas, Color, Rect};

use crate::format;
use crate::model::SortKey;
use crate::model::{Browser, Entry, TextField};
use crate::places::Sections;
use crate::theme::Palette;
use crate::usage::Session;

// Logical pixels.
pub const ROW: i32 = 30;
const HEADER: i32 = 46;
const COLUMNS: i32 = 28;
const FOOTER: i32 = 28;
const SIDEBAR: i32 = 190;
const PAD: i32 = 16;
const DATE: i32 = 150;
const KIND: i32 = 120;
const SIZE: i32 = 110;

#[derive(Clone, Debug, PartialEq)]
pub enum Hit {
    Back,
    Forward,
    Up,
    Folder(PathBuf),
    Row(usize),
    Size(usize),
    Usage,
    Sort(SortKey),
    /// The menu around its items.
    MenuBody,
    MenuItem(usize),
}

#[derive(Default)]
pub struct Hits(Vec<(Rect, Hit)>);

impl Hits {
    pub fn push(&mut self, area: Rect, hit: Hit) {
        self.0.push((area, hit));
    }

    pub fn areas(&self) -> impl Iterator<Item = &(Rect, Hit)> {
        self.0.iter()
    }

    /// In physical pixels. What was drawn last is on top.
    pub fn at(&self, x: i32, y: i32) -> Option<&Hit> {
        self.0
            .iter()
            .rev()
            .find(|(r, _)| x >= r.x && y >= r.y && x < r.x + r.w && y < r.y + r.h)
            .map(|(_, hit)| hit)
    }
}

/// A folder's size as shown.
pub struct Size {
    pub bytes: u64,
    pub done: bool,
    /// When the oldest part of it was counted, in Unix seconds.
    pub counted: u64,
}

/// What the window shows on top of the folder itself.
pub struct Overlay<'a> {
    pub rename: Option<&'a TextField>,
    /// A progress or result line, and whether it is an error.
    pub notice: Option<(&'a str, bool)>,
    /// Calculated folder sizes, and whether each is finished.
    pub sizes: &'a HashMap<PathBuf, Size>,
    pub places: &'a Sections,
    pub home: &'a Path,
    /// Set while the disk usage tree replaces the file list.
    pub usage: Option<&'a Session>,
}

pub fn rows_on_screen(height: i32) -> usize {
    ((height - HEADER - COLUMNS - FOOTER).max(0) / ROW) as usize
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

#[derive(Clone, Copy)]
enum Arrow {
    Left,
    Right,
    Up,
}

/// A chevron built from small squares, as fonts may lack arrow glyphs.
fn arrow(cv: &mut Canvas<'_>, cx: i32, cy: i32, way: Arrow, scale: i32, color: Color) {
    for i in -4..=4_i32 {
        let bend = i.abs() - 2;
        let (x, y) = match way {
            Arrow::Left => (bend, i),
            Arrow::Right => (-bend, i),
            Arrow::Up => (i, bend),
        };
        cv.fill_rect(
            Rect::new(cx + x * scale, cy + y * scale, 2 * scale, scale),
            color,
        );
    }
}

fn accent(name: &str, fallback: Color) -> Color {
    let ext = name
        .rsplit_once('.')
        .map_or("", |(_, e)| e)
        .to_ascii_lowercase();
    match ext.as_str() {
        "rs" | "c" | "cpp" | "h" | "py" | "js" | "ts" | "sh" | "toml" | "json" | "kdl" | "lua" => {
            Color::rgb(60, 180, 190)
        }
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "svg" => Color::rgb(190, 110, 210),
        "mp3" | "flac" | "ogg" | "wav" | "opus" => Color::rgb(230, 150, 60),
        "mp4" | "mkv" | "webm" | "mov" => Color::rgb(225, 90, 90),
        "zip" | "gz" | "xz" | "zst" | "tar" | "7z" | "rar" => Color::rgb(200, 170, 60),
        "pdf" | "md" | "txt" | "doc" | "docx" | "odt" => Color::rgb(100, 150, 230),
        _ => fallback,
    }
}

fn icon(cv: &mut Canvas<'_>, x: i32, y: i32, scale: i32, entry: &Entry, colors: &Palette) {
    let s = |v: i32| v * scale;
    if entry.is_dir {
        cv.fill_rect(Rect::new(x, y + s(8), s(7), s(3)), colors.folder);
        let body = Rect::new(x, y + s(10), s(17), s(12));
        cv.fill_rounded_rect(body, s(2) as f32, colors.folder);
    } else {
        let color = accent(&entry.label, colors.dim);
        let page = Rect::new(x + s(2), y + s(7), s(13), s(16));
        cv.stroke_rounded_rect(page, s(2) as f32, s(1) as f32, color);
        cv.fill_rect(Rect::new(x + s(5), y + s(16), s(7), s(3)), color);
    }
}

/// The disk usage tree, in place of the file list and footer.
#[allow(clippy::too_many_arguments)]
fn usage_tree(
    cv: &mut Canvas<'_>,
    fonts: &mut Fonts,
    session: &Session,
    over: &Overlay,
    colors: &Palette,
    side: i32,
    scale: i32,
    hits: &mut Hits,
) {
    let s = |v: i32| v * scale;
    let px = s(14) as u16;
    let small = s(12) as u16;
    let (w, h) = (cv.w, cv.h);
    let size_x = w - s(SIZE);
    let share_x = size_x - s(64);
    let bar_x = share_x - s(if w - side >= s(560) { 190 } else { 0 });
    let head = s(HEADER + 18);
    fonts.draw(cv, side + s(PAD), head, small, colors.dim, "Largest first");
    fonts.draw(cv, share_x, head, small, colors.dim, "Share");
    fonts.draw(cv, size_x, head, small, colors.dim, "On disk");

    let top = s(HEADER + COLUMNS);
    let rows = session.rows();
    for (line, (index, row)) in rows
        .iter()
        .enumerate()
        .skip(session.scroll as usize)
        .enumerate()
    {
        let y = top + s(ROW * line as i32);
        if y + s(ROW) > h - s(FOOTER) {
            break;
        }
        let rect = Rect::new(side + s(6), y + s(1), w - side - s(12), s(ROW - 2));
        if index == session.selected {
            cv.fill_rounded_rect(rect, s(6) as f32, colors.selected);
        }
        hits.0.push((rect, Hit::Row(index)));
        let node = row.node;
        let x = side + s(PAD) + s(18) * row.depth.min(12) as i32;
        let baseline = y + s(20);
        if node.is_dir {
            let mark = if node.open { "−" } else { "+" };
            fonts.draw(cv, x, baseline, px, colors.dim, mark);
            cv.fill_rect(Rect::new(x + s(16), y + s(9), s(6), s(3)), colors.folder);
            cv.fill_rounded_rect(
                Rect::new(x + s(16), y + s(11), s(15), s(10)),
                s(2) as f32,
                colors.folder,
            );
        }
        let name = fit(
            fonts,
            px,
            &node.name.to_string_lossy(),
            (bar_x - x - s(48)).max(0),
        );
        let color = if node.summed > 0 {
            colors.dim
        } else {
            colors.text
        };
        fonts.draw(cv, x + s(38), baseline, px, color, &name);

        let share = node.size as f64 / row.parent.max(1) as f64;
        if bar_x < share_x {
            let track = share_x - bar_x - s(16);
            let filled = (f64::from(track) * share.min(1.0)) as i32;
            cv.fill_rect(Rect::new(bar_x, y + s(12), track, s(6)), colors.selected);
            cv.fill_rect(Rect::new(bar_x, y + s(12), filled, s(6)), colors.folder);
        }
        let percent = format!("{:.0}%", share * 100.0);
        fonts.draw(cv, share_x, baseline, small, colors.dim, &percent);
        fonts.draw(
            cv,
            size_x,
            baseline,
            small,
            colors.text,
            &format::size(node.size),
        );
    }

    let (files, bytes) = session.counted;
    if session.root.is_none() {
        let text = format!("Scanning… {files} files, {}", format::size(bytes));
        fonts.draw(cv, side + s(PAD), top + s(24), px, colors.dim, &text);
    }
    cv.fill_rect(Rect::new(0, h - s(FOOTER), w, s(FOOTER)), colors.bar);
    let (color, status) = match over.notice {
        Some((text, error)) => (
            if error { colors.error } else { colors.text },
            text.to_owned(),
        ),
        None => {
            let skipped = match session.unreadable {
                0 => String::new(),
                n => format!("  ·  {n} unreadable, not counted"),
            };
            (
                colors.dim,
                format!("Arrows: open and close  ·  Enter: show in folder  ·  Esc: close{skipped}"),
            )
        }
    };
    let status = fit(fonts, small, &status, w - s(2 * PAD));
    fonts.draw(cv, s(PAD), h - s(10), small, color, &status);
}

/// Where the file list starts, in logical pixels.
pub fn list_left(width: i32) -> i32 {
    if width >= 620 { SIDEBAR } else { 0 }
}

/// The bottom of the row on screen line `line`, in logical pixels.
pub fn row_bottom(line: i32) -> i32 {
    HEADER + COLUMNS + ROW * (line + 1)
}

/// Whether a point, in logical pixels, is among the files.
pub fn in_list(x: i32, y: i32, width: i32, height: i32) -> bool {
    x >= list_left(width) && y >= HEADER + COLUMNS && y < height - FOOTER
}

pub fn draw(
    cv: &mut Canvas<'_>,
    fonts: &mut Fonts,
    b: &Browser,
    over: &Overlay,
    colors: &Palette,
    first: usize,
    scale: i32,
) -> Hits {
    let s = |v: i32| v * scale;
    let px = s(14) as u16;
    let small = s(12) as u16;
    let (w, h) = (cv.w, cv.h);
    let mut hits = Hits::default();
    cv.clear(colors.base);

    let side = s(list_left(w / scale));
    let body = h - s(HEADER + FOOTER);
    cv.fill_rect(Rect::new(0, 0, w, s(HEADER)), colors.bar);
    cv.fill_rect(Rect::new(0, s(HEADER), side, body), colors.bar);
    cv.fill_rect(Rect::new(side, s(HEADER), w - side, body), colors.panel);

    // Back, forward, up.
    for (i, (way, hit)) in [
        (Arrow::Left, Hit::Back),
        (Arrow::Right, Hit::Forward),
        (Arrow::Up, Hit::Up),
    ]
    .into_iter()
    .enumerate()
    {
        let rect = Rect::new(s(8 + 32 * i as i32), s(8), s(30), s(30));
        let enabled = match hit {
            Hit::Back => b.can_go_back(),
            Hit::Forward => b.can_go_forward(),
            _ => b.dir.parent().is_some(),
        };
        let color = if enabled {
            colors.text
        } else {
            colors.dim.alpha(90)
        };
        arrow(cv, rect.x + s(14), rect.y + s(15), way, scale, color);
        hits.0.push((rect, hit));
    }

    // What has been typed sits on the right; breadcrumbs take the rest.
    let mut right = w - s(PAD);
    if !b.query.is_empty() {
        let width = (w / 3).min(s(320));
        let field = Rect::new(w - width - s(10), s(8), width, s(30));
        cv.fill_rounded_rect(field, s(8) as f32, colors.field);
        let query = fit(fonts, px, &b.query, width - s(24));
        fonts.draw(cv, field.x + s(10), s(28), px, colors.text, &query);
        let caret = field.x + s(11) + fonts.measure(px, &query).0;
        cv.fill_rect(Rect::new(caret, s(15), s(1), s(17)), colors.text);
        right = field.x - s(PAD);
    }
    let mut crumbs: Vec<(String, &Path)> = Vec::new();
    for dir in b.dir.ancestors() {
        if dir == over.home {
            crumbs.push(("Home".into(), dir));
            break;
        }
        let label = dir
            .file_name()
            .map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned());
        crumbs.push((label, dir));
    }
    // Nearest first: keep as many as fit.
    let left = s(112);
    let gap = s(20);
    let mut used = 0;
    let mut shown = Vec::new();
    for (label, dir) in crumbs {
        let label = fit(fonts, px, &label, s(200));
        let width = fonts.measure(px, &label).0;
        if !shown.is_empty() && used + width + gap > right - left - gap {
            shown.push(("…".to_owned(), dir, fonts.measure(px, "…").0));
            break;
        }
        used += width + gap;
        shown.push((label, dir, width));
    }
    let mut x = left;
    for (i, (label, dir, width)) in shown.iter().enumerate().rev() {
        let color = if i == 0 { colors.text } else { colors.dim };
        fonts.draw(cv, x, s(28), px, color, label);
        hits.0.push((
            Rect::new(x - s(6), s(8), width + s(12), s(30)),
            Hit::Folder(dir.to_path_buf()),
        ));
        x += width;
        if i != 0 {
            fonts.draw(cv, x + s(7), s(28), px, colors.dim, "›");
            x += gap;
        }
    }

    // Sidebar.
    if side > 0 {
        let mut y = s(HEADER + 6);
        for (title, places) in over.places {
            if y + s(24) > h - s(FOOTER) {
                break;
            }
            fonts.draw(cv, s(PAD), y + s(17), small, colors.dim, title);
            y += s(24);
            for place in places {
                if y + s(28) > h - s(FOOTER) {
                    break;
                }
                let rect = Rect::new(s(6), y, side - s(12), s(28));
                if place.path == b.dir {
                    cv.fill_rounded_rect(rect, s(6) as f32, colors.selected);
                }
                let label = fit(fonts, px, &place.label, side - s(2 * PAD));
                fonts.draw(cv, s(PAD), y + s(19), px, colors.text, &label);
                hits.0.push((rect, Hit::Folder(place.path.clone())));
                y += s(28);
            }
            y += s(8);
        }
        if y + s(28) <= h - s(FOOTER) {
            let rect = Rect::new(s(6), y, side - s(12), s(28));
            if over.usage.is_some() {
                cv.fill_rounded_rect(rect, s(6) as f32, colors.selected);
            }
            fonts.draw(cv, s(PAD), y + s(19), px, colors.text, "Disk usage");
            hits.0.push((rect, Hit::Usage));
        }
    }

    if let Some(session) = over.usage {
        usage_tree(cv, fonts, session, over, colors, side, scale, &mut hits);
        return hits;
    }

    // Columns, dropped from the left as the window narrows.
    let list = w - side;
    let size_x = w - s(SIZE);
    let kind_x = (list >= s(560)).then(|| size_x - s(KIND));
    let date_x = (list >= s(440)).then(|| kind_x.unwrap_or(size_x) - s(DATE));
    let name_end = date_x.or(kind_x).unwrap_or(size_x) - s(12);
    let head = s(HEADER + 18);
    let columns = [
        (Some(side + s(PAD)), name_end, "Name", SortKey::Name),
        (
            date_x,
            kind_x.unwrap_or(size_x) - s(12),
            "Date modified",
            SortKey::Modified,
        ),
        (kind_x, size_x - s(12), "Type", SortKey::Type),
        (Some(size_x), w - s(8), "Size", SortKey::Size),
    ];
    for (x, end, title, key) in columns {
        let Some(x) = x else { continue };
        let sorted = b.sort.key == key;
        let color = if sorted { colors.text } else { colors.dim };
        fonts.draw(cv, x, head, small, color, title);
        if sorted {
            // A small triangle: up for ascending.
            let left = x + fonts.measure(small, title).0 + s(6);
            for i in 0..4 {
                let half = if b.sort.descending { 3 - i } else { i };
                cv.fill_rect(
                    Rect::new(left + s(3 - half), head - s(7 - i), s(2 * half + 1), s(1)),
                    color,
                );
            }
        }
        hits.0.push((
            Rect::new(x - s(6), s(HEADER), end - x + s(6), s(COLUMNS)),
            Hit::Sort(key),
        ));
    }

    let now = SystemTime::now();
    let top = s(HEADER + COLUMNS);
    for (line, index) in (first..b.len()).enumerate() {
        let y = top + s(ROW * line as i32);
        if y + s(ROW) > h - s(FOOTER) {
            break;
        }
        let Some(entry) = b.row(index) else { break };
        let row = Rect::new(side + s(6), y + s(1), list - s(12), s(ROW - 2));
        if b.is_selected(index) {
            cv.fill_rounded_rect(row, s(6) as f32, colors.selected);
        } else if index == b.selected {
            cv.stroke_rounded_rect(row, s(6) as f32, s(1) as f32, colors.selected);
        }
        hits.0.push((row, Hit::Row(index)));
        icon(cv, side + s(PAD), y, scale, entry, colors);
        let x = side + s(PAD + 28);
        let baseline = y + s(20);
        match over.rename.filter(|_| index == b.selected) {
            Some(field) => {
                cv.fill_rect(
                    Rect::new(x - s(4), y + s(3), w - x - s(8), s(ROW - 6)),
                    colors.field,
                );
                if field.whole {
                    let width = fonts.measure(px, &field.text).0;
                    cv.fill_rect(Rect::new(x, y + s(6), width, s(18)), colors.selected);
                }
                fonts.draw(cv, x, baseline, px, colors.text, &field.text);
                let caret = x + fonts.measure(px, &field.text[..field.caret]).0;
                cv.fill_rect(Rect::new(caret, y + s(7), s(1), s(16)), colors.text);
                continue;
            }
            None => {
                let name = fit(fonts, px, &entry.label, name_end - x);
                fonts.draw(cv, x, baseline, px, colors.text, &name);
            }
        }
        if let (Some(x), Some(modified)) = (date_x, entry.modified) {
            fonts.draw(
                cv,
                x,
                baseline,
                small,
                colors.dim,
                &format::date(modified, now),
            );
        }
        if let Some(x) = kind_x {
            let kind = fit(
                fonts,
                small,
                &format::kind(&entry.label, entry.is_dir),
                s(KIND - 8),
            );
            fonts.draw(cv, x, baseline, small, colors.dim, &kind);
        }
        let size = if !entry.is_dir {
            format::size(entry.size)
        } else {
            let cell = Rect::new(size_x - s(6), y, s(SIZE - 6), s(ROW));
            hits.0.push((cell, Hit::Size(index)));
            match over.sizes.get(&b.dir.join(&entry.name)) {
                Some(size) if !size.done => format!("{}…", format::size(size.bytes)),
                // Say how old a number is once it may have drifted.
                Some(size) => match crate::sizes::now().saturating_sub(size.counted) {
                    0..3600 => format::size(size.bytes),
                    age @ 3600..86400 => format!("{} · {} h", format::size(size.bytes), age / 3600),
                    age => format!("{} · {} d", format::size(size.bytes), age / 86400),
                },
                None => "Calculate size".into(),
            }
        };
        fonts.draw(cv, size_x, baseline, small, colors.dim, &size);
    }

    if b.len() == 0 {
        let what = if b.loading() {
            "Loading…"
        } else if b.query.is_empty() {
            "Empty folder"
        } else {
            "No matches"
        };
        fonts.draw(cv, side + s(PAD), top + s(24), px, colors.dim, what);
    }

    // Footer: a notice, an error, or the count.
    cv.fill_rect(Rect::new(0, h - s(FOOTER), w, s(FOOTER)), colors.bar);
    let count = b.len();
    let (color, status) = if let Some((text, error)) = over.notice {
        (
            if error { colors.error } else { colors.text },
            text.to_owned(),
        )
    } else if let Some(e) = &b.error {
        (colors.error, e.clone())
    } else if b.loading() {
        (colors.dim, "Loading…".to_owned())
    } else {
        let noun = match (b.query.is_empty(), count) {
            (true, 1) => "item",
            (true, _) => "items",
            (false, 1) => "match",
            (false, _) => "matches",
        };
        let chosen = b
            .marked()
            .map_or_else(String::new, |n| format!("  ·  {n} selected"));
        (colors.dim, format!("{count} {noun}{chosen}"))
    };
    let status = fit(fonts, small, &status, w - s(2 * PAD));
    fonts.draw(cv, s(PAD), h - s(10), small, color, &status);
    hits
}
