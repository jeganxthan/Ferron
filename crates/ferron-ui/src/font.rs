use std::collections::HashMap;
use std::os::fd::AsRawFd;
use std::process::Command;
use std::sync::Mutex;

use swash::scale::{Render, ScaleContext, Source};
use swash::zeno::Format;
use swash::{
    FontRef,
    scale::{StrikeWith, image::Content},
    shape::ShapeContext,
    text::Codepoint,
};
use unicode_segmentation::UnicodeSegmentation;

use crate::gfx::{Canvas, Color};

pub struct Glyph {
    pub w: i32,
    pub h: i32,
    pub left: i32,
    pub top: i32,
    pub adv: f32,
    pub cov: Vec<u8>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Face {
    #[default]
    Regular,
    Bold,
    Mono,
}

impl From<bool> for Face {
    fn from(bold: bool) -> Self {
        if bold { Self::Bold } else { Self::Regular }
    }
}

pub struct Fonts {
    regular_data: Option<FontRef<'static>>,
    bold_data: Option<FontRef<'static>>,
    scale_ctx: ScaleContext,
    emoji: HashMap<Box<str>, (u16, Option<Glyph>)>,
    cache: HashMap<(Face, u16, char), Option<Glyph>>,
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    pub fn new() -> Self {
        // Share font bytes and stable Swash cache keys across all canvases.
        static REGULAR: std::sync::OnceLock<Option<FontRef<'static>>> = std::sync::OnceLock::new();
        static BOLD: std::sync::OnceLock<Option<FontRef<'static>>> = std::sync::OnceLock::new();
        let regular_data = *REGULAR.get_or_init(|| {
            ["sans-serif:weight=medium", "sans-serif", "DejaVu Sans"]
                .into_iter()
                .find_map(load_valid_font)
        });
        let bold_data = *BOLD.get_or_init(|| {
            ["sans-serif:weight=bold", "DejaVu Sans:bold"]
                .into_iter()
                .find_map(load_valid_font)
                .or(regular_data)
        });

        Self {
            regular_data,
            bold_data,
            scale_ctx: ScaleContext::new(),
            cache: HashMap::new(),
            emoji: HashMap::new(),
        }
    }

    fn face(&self, face: Face) -> Option<FontRef<'static>> {
        // Only a few surfaces show code, so the font is loaded on first use.
        static MONO: std::sync::OnceLock<Option<FontRef<'static>>> = std::sync::OnceLock::new();
        match face {
            Face::Regular => self.regular_data,
            Face::Bold => self.bold_data.or(self.regular_data),
            Face::Mono => MONO
                .get_or_init(|| {
                    ["monospace", "DejaVu Sans Mono"]
                        .into_iter()
                        .find_map(load_valid_font)
                })
                .or(self.regular_data),
        }
    }

    pub fn has_font(&self) -> bool {
        self.face(Face::Regular).is_some()
    }

    fn glyph(&mut self, face: Face, px: u16, ch: char) -> Option<&Glyph> {
        let key = (face, px, ch);
        if !self.cache.contains_key(&key) {
            let g = self.rasterize(face, px, ch);
            // Titles and search queries can introduce new characters indefinitely.
            if self.cache.len() >= 2048 {
                self.cache.clear();
            }
            self.cache.insert(key, g);
        }
        self.cache.get(&key).and_then(|g| g.as_ref())
    }

    fn rasterize(&mut self, face: Face, px: u16, ch: char) -> Option<Glyph> {
        let mut font = self.face(face)?;
        let mut gid = font.charmap().map(ch);
        if gid == 0 && face == Face::Mono {
            font = self.face(Face::Regular)?;
            gid = font.charmap().map(ch);
        }
        // Another script: borrow the character from a font that has it.
        if gid == 0
            && !ch.is_ascii()
            && let Some(other) = fallback(ch)
        {
            font = other;
            gid = other.charmap().map(ch);
        }
        // Fontconfig can select the same variable font file for both faces.
        let coords = if face == Face::Bold {
            font.variations()
                .normalized_coords([("wght", 700.0)])
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let adv = font
            .glyph_metrics(&coords)
            .scale(px as f32)
            .advance_width(gid);

        let mut scaler = self
            .scale_ctx
            .builder(font)
            .normalized_coords(&coords)
            .size(px as f32)
            .hint(true)
            .build();

        let Some(image) = Render::new(&[Source::Outline])
            .format(Format::Alpha)
            .render(&mut scaler, gid)
        else {
            return Some(Glyph {
                w: 0,
                h: 0,
                left: 0,
                top: 0,
                adv,
                cov: Vec::new(),
            });
        };

        let w = image.placement.width as i32;
        let h = image.placement.height as i32;
        if w <= 0 || h <= 0 {
            return Some(Glyph {
                w: 0,
                h: 0,
                left: 0,
                top: 0,
                adv,
                cov: Vec::new(),
            });
        }

        // Apply mild gamma boost so thin anti-aliased light-on-dark stems stay crisp.
        let cov = image
            .data
            .into_iter()
            .map(|a| {
                if a == 0 || a == 255 {
                    a
                } else {
                    ((a as f32 / 255.0).powf(0.82) * 255.0).round() as u8
                }
            })
            .collect();

        Some(Glyph {
            w,
            h,
            left: image.placement.left,
            top: image.placement.top,
            adv,
            cov,
        })
    }

    fn emoji_glyph(&mut self, px: u16, seq: &str) -> Option<&Glyph> {
        if seq.len() > 128 {
            return None;
        }
        if !matches!(self.emoji.get(seq), Some((size, _)) if *size == px) {
            let glyph = self.render_emoji(px, seq);
            if self.emoji.len() >= 256 {
                self.emoji.clear();
            }
            self.emoji.insert(seq.into(), (px, glyph));
        }
        self.emoji.get(seq)?.1.as_ref()
    }

    fn render_emoji(&mut self, px: u16, seq: &str) -> Option<Glyph> {
        let font = emoji_font()?;
        let mut context = ShapeContext::new();
        let mut shaper = context.builder(font).size(px as f32).build();
        shaper.add_str(seq);
        let mut ids = Vec::new();
        shaper.shape_with(|cluster| {
            ids.extend(
                cluster
                    .glyphs
                    .iter()
                    .filter(|g| g.advance > 0.)
                    .map(|g| g.id),
            );
        });
        // Unsupported combinations fall back to their individual components.
        let &[id] = ids.as_slice() else {
            return None;
        };
        if id == 0 {
            return None;
        }
        let mut scaler = self.scale_ctx.builder(font).size(px as f32).build();
        let image = Render::new(&[
            Source::ColorOutline(0),
            Source::ColorBitmap(StrikeWith::BestFit),
        ])
        .render(&mut scaler, id)?;
        if image.content != Content::Color {
            return None;
        }
        let w = image.placement.width as i32;
        let h = image.placement.height as i32;
        let adv = (px as f32 * 1.2).max(w as f32);
        Some(Glyph {
            w,
            h,
            left: (adv as i32 - w) / 2,
            top: (h + self.cap_height(px).round() as i32) / 2,
            adv,
            cov: image.data,
        })
    }

    fn visit(&mut self, face: Face, px: u16, text: &str, mut emit: impl FnMut(&Glyph, bool)) {
        if text.is_ascii() {
            for ch in text.chars() {
                if let Some(g) = self.glyph(face, px, ch) {
                    emit(g, false);
                }
            }
            return;
        }
        for seq in text.graphemes(true) {
            let first = seq.chars().next().unwrap();
            let emoji = !seq.contains('\u{fe0e}')
                && (seq.contains(['\u{fe0f}', '\u{20e3}'])
                    || (!first.is_ascii()
                        && first.is_emoji()
                        && (first >= '\u{1f000}'
                            || self.face(face).is_some_and(|f| f.charmap().map(first) == 0))));
            if emoji && let Some(g) = self.emoji_glyph(px, seq) {
                emit(g, true);
                continue;
            }
            for ch in seq.chars() {
                if matches!(
                    ch,
                    '\u{fe0e}' | '\u{fe0f}' | '\u{200d}' | '\u{e0020}'..='\u{e007f}'
                ) {
                    continue;
                }
                if emoji
                    && ch.is_emoji()
                    && !ch.is_ascii()
                    && seq.len() != ch.len_utf8()
                    && let Some(g) = self.emoji_glyph(px, ch.encode_utf8(&mut [0; 4]))
                {
                    emit(g, true);
                } else if let Some(g) = self.glyph(face, px, ch) {
                    emit(g, false);
                }
            }
        }
    }

    pub fn measure(&mut self, px: u16, text: &str) -> (i32, i32) {
        self.measure_styled(Face::Regular, px, text)
    }

    pub fn measure_styled(&mut self, face: impl Into<Face>, px: u16, text: &str) -> (i32, i32) {
        let face = face.into();
        let Some(font) = self.face(face) else {
            return (0, px as i32);
        };
        let metrics = font.metrics(&[]).scale(px as f32);
        let mut width = 0.0f32;
        self.visit(face, px, text, |g, _| width += g.adv);
        (
            width.ceil() as i32,
            (metrics.ascent + metrics.descent).ceil() as i32,
        )
    }

    pub fn cap_height(&self, px: u16) -> f32 {
        self.face(Face::Regular)
            .map(|f| {
                let m = f.metrics(&[]).scale(px as f32);
                if m.cap_height > 0.0 {
                    m.cap_height
                } else {
                    m.ascent * 0.72
                }
            })
            .unwrap_or(px as f32 * 0.72)
    }

    pub fn draw(
        &mut self,
        cv: &mut Canvas<'_>,
        x: i32,
        baseline_y: i32,
        px: u16,
        color: Color,
        text: &str,
    ) {
        self.draw_styled(cv, x, baseline_y, Face::Regular, px, color, text);
    }

    #[allow(clippy::too_many_arguments)]
    pub fn draw_styled(
        &mut self,
        cv: &mut Canvas<'_>,
        x: i32,
        baseline_y: i32,
        face: impl Into<Face>,
        px: u16,
        color: Color,
        text: &str,
    ) {
        let face = face.into();
        let mut pen_x = x as f32;
        self.visit(face, px, text, |g, emoji| {
            let gx = pen_x.round() as i32 + g.left;
            let gy = baseline_y - g.top;
            let w = g.w;
            let h = g.h;
            for row in 0..h {
                for col in 0..w {
                    let index = (row * w + col) as usize;
                    if emoji {
                        let rgba = &g.cov[index * 4..];
                        cv.blend_cov(
                            gx + col,
                            gy + row,
                            Color::rgba(rgba[0], rgba[1], rgba[2], color.a() as u8),
                            rgba[3],
                        );
                        continue;
                    }
                    let a = g.cov[index];
                    if a > 0 {
                        cv.blend_cov(gx + col, gy + row, color, a);
                    }
                }
            }
            pen_x += g.adv;
        });
    }
}

fn emoji_font() -> Option<FontRef<'static>> {
    static FONT: std::sync::OnceLock<Option<FontRef<'static>>> = std::sync::OnceLock::new();
    *FONT.get_or_init(|| {
        let bytes = load_fc_font("emoji:color=true")
            .filter(|bytes| {
                FontRef::from_index(bytes, 0).is_some_and(|font| {
                    font.charmap().map('😀') != 0 && {
                        let mut ctx = ScaleContext::new();
                        let scaler = ctx.builder(font).build();
                        scaler.has_color_bitmaps() || scaler.has_color_outlines()
                    }
                })
            })
            .or_else(|| {
                [
                    "/usr/lib64/firefox/fonts/TwemojiMozilla.ttf",
                    "/usr/lib/firefox/fonts/TwemojiMozilla.ttf",
                ]
                .iter()
                .find_map(|path| std::fs::read(path).ok())
            })?;
        FontRef::from_index(Box::leak(bytes.into_boxed_slice()), 0)
    })
}

fn load_valid_font(pattern: &str) -> Option<FontRef<'static>> {
    let bytes = load_fc_font(pattern)?;
    FontRef::from_index(&bytes, 0)?;
    FontRef::from_index(Box::leak(bytes.into_boxed_slice()), 0)
}

/// A system font holding `ch`. Asks fontconfig only if none found so far does.
fn fallback(ch: char) -> Option<FontRef<'static>> {
    static FOUND: Mutex<Vec<(String, FontRef<'static>)>> = Mutex::new(Vec::new());
    static MISSING: Mutex<Vec<char>> = Mutex::new(Vec::new());
    let mut found = FOUND.lock().ok()?;
    if let Some((_, font)) = found.iter().find(|(_, f)| f.charmap().map(ch) != 0) {
        return Some(*font);
    }
    let mut missing = MISSING.lock().ok()?;
    if missing.contains(&ch) {
        return None;
    }
    let font = (|| {
        let pattern = format!("sans-serif:charset={:x}", u32::from(ch));
        let out = Command::new("fc-match")
            .args(["-f", "%{index}\n%{file}", &pattern])
            .output()
            .ok()?;
        let out = String::from_utf8(out.stdout).ok()?;
        let (index, path) = out.split_once('\n')?;
        if found.iter().any(|(p, _)| p == path) {
            return None;
        }
        // The low bits pick the face in a collection.
        let index = index.parse::<usize>().ok()? & 0xffff;
        let font = FontRef::from_index(map(path)?, index)?;
        // fontconfig always names some font, with or without the character.
        (font.charmap().map(ch) != 0).then(|| (path.to_owned(), font))
    })();
    match font {
        Some((path, font)) => {
            found.push((path, font));
            Some(font)
        }
        None => {
            if missing.len() < 512 {
                missing.push(ch);
            }
            None
        }
    }
}

/// Maps a font file for the life of the program: only the parts drawn are read,
/// which matters for fonts of tens of megabytes.
fn map(path: &str) -> Option<&'static [u8]> {
    let file = std::fs::File::open(path).ok()?;
    let length = usize::try_from(file.metadata().ok()?.len())
        .ok()
        .filter(|&n| n > 0)?;
    // SAFETY: a private read-only mapping of an open file, never unmapped.
    unsafe {
        let start = libc::mmap(
            std::ptr::null_mut(),
            length,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        );
        (start != libc::MAP_FAILED).then(|| std::slice::from_raw_parts(start.cast::<u8>(), length))
    }
}

fn load_fc_font(pattern: &str) -> Option<Vec<u8>> {
    let out = Command::new("fc-match")
        .args(["-f", "%{file}", pattern])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let path = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if path.is_empty() {
        return None;
    }
    std::fs::read(path).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn other_scripts_are_borrowed_from_a_font_that_has_them() {
        // Only meaningful where such fonts are installed.
        for ch in ['\u{4e2d}', '\u{0b95}', '\u{0915}'] {
            if let Some(font) = fallback(ch) {
                assert_ne!(font.charmap().map(ch), 0);
            }
        }
        // Never a character, so no font has it.
        assert!(fallback('\u{10ffff}').is_none());
    }

    #[test]
    fn emoji_preserve_color_and_ascii_spacing() {
        let mut fonts = Fonts::new();
        let digits = fonts.measure(24, "123");
        assert!(fonts.emoji.is_empty());
        if emoji_font().is_none() || !fonts.has_font() {
            return;
        }
        let mut pixels = [0; 64 * 48];
        fonts.draw(
            &mut Canvas::new(&mut pixels, 64, 48),
            0,
            32,
            24,
            Color::rgb(255, 255, 255),
            "😀",
        );
        assert!(pixels.iter().any(|p| (p >> 16) & 255 != p & 255));
        assert_eq!(fonts.measure(24, "123"), digits);
        assert_eq!(fonts.measure(24, "😀").0, fonts.measure(24, "😀️").0);
    }

    #[test]
    fn glyph_cache_stays_bounded_across_changing_titles() {
        let mut fonts = Fonts::new();
        // Missing characters are cached too, even without installed fonts.
        fonts.regular_data = None;
        for ch in ('a'..).take(5000) {
            fonts.glyph(Face::Regular, 14, ch);
            assert!(fonts.cache.len() <= 2048);
        }
        assert!(!fonts.cache.is_empty());
    }
}
