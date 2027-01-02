//! Colours, following Ferron's light or dark theme.

use ferron_themes::{ThemeKind, settings_path};
use ferron_ui::gfx::Color;

const DEFAULT_OPACITY: f64 = 0.2;

#[derive(PartialEq)]
pub struct Palette {
    /// The window itself; the wallpaper shows through as far as its alpha allows.
    pub base: Color,
    /// Laid over `base` behind the header and footer.
    pub bar: Color,
    /// Laid over `base` behind the file list, where most of the reading is.
    pub panel: Color,
    pub field: Color,
    pub selected: Color,
    pub text: Color,
    pub dim: Color,
    pub folder: Color,
    pub error: Color,
    /// Opaque: the menu lies over text.
    pub menu: Color,
}

impl Palette {
    pub fn new(theme: ThemeKind, opacity: f64) -> Self {
        let alpha = |o: f64| (o.clamp(0.0, 1.0) * 255.0).round() as u8;
        match theme {
            ThemeKind::Black => Self {
                base: Color::rgba(0, 0, 0, alpha(opacity)),
                bar: Color::rgba(0, 0, 0, 135),
                panel: Color::rgba(0, 0, 0, 140),
                field: Color::rgba(0, 0, 0, 220),
                selected: Color::rgba(255, 255, 255, 36),
                text: Color::rgb(236, 238, 242),
                dim: Color::rgb(165, 171, 183),
                folder: Color::rgb(108, 160, 235),
                error: Color::rgb(240, 130, 120),
                menu: Color::rgb(30, 32, 37),
            },
            ThemeKind::White => Self {
                // Dark text needs more behind it than light text does.
                base: Color::rgba(245, 246, 248, alpha(opacity.max(0.6))),
                bar: Color::rgba(255, 255, 255, 90),
                panel: Color::rgba(255, 255, 255, 150),
                field: Color::rgba(255, 255, 255, 235),
                selected: Color::rgba(15, 23, 42, 30),
                text: Color::rgb(24, 27, 33),
                dim: Color::rgb(78, 85, 99),
                folder: Color::rgb(40, 100, 200),
                error: Color::rgb(180, 45, 35),
                menu: Color::rgb(250, 250, 252),
            },
        }
    }

    /// Reads `appearance.theme` and `files.background_opacity` from Ferron's settings.
    pub fn load() -> Self {
        let theme = ThemeKind::load_saved().unwrap_or_default();
        let opacity = settings_path()
            .and_then(std::fs::read_to_string)
            .ok()
            .and_then(|text| opacity_in(&text));
        Self::new(theme, opacity.unwrap_or(DEFAULT_OPACITY))
    }
}

fn opacity_in(settings: &str) -> Option<f64> {
    let value: toml::Table = settings.parse().ok()?;
    let opacity = value.get("files")?.get("background_opacity")?;
    opacity
        .as_float()
        .or_else(|| opacity.as_integer().map(|i| i as f64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opacity_is_read_from_the_files_table() {
        assert_eq!(opacity_in("[files]\nbackground_opacity = 0.5"), Some(0.5));
        assert_eq!(opacity_in("[files]\nbackground_opacity = 1"), Some(1.0));
        assert_eq!(opacity_in("[appearance]\ntheme = \"black\""), None);
        assert_eq!(Palette::new(ThemeKind::Black, 7.0).base.a(), 255);
    }
}
