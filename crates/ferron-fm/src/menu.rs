//! The right-click menu, drawn inside the window.

use ferron_ui::font::Fonts;
use ferron_ui::gfx::{Canvas, Rect};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::model::SortKey;
use crate::paste::{Policy, Transfer};
use crate::theme::Palette;
use crate::view::{Hit, Hits};
use crate::{App, Browser};

#[derive(Clone, Copy)]
pub enum Action {
    Restore,
    Undo,
    /// The answer to a name clash.
    Clash(Policy),
    Cancel,
    Open,
    Cut,
    Copy,
    Paste,
    Rename,
    Trash,
    FolderSize,
    NewFolder,
    SelectAll,
    Hidden,
    Sort(SortKey),
    DiskUsage,
    Reload,
}

struct Item {
    label: &'static str,
    keys: &'static str,
    action: Action,
    checked: bool,
    /// Starts a new group.
    gap: bool,
}

pub struct Menu {
    /// Where it was asked for, in physical pixels.
    at: (i32, i32),
    items: Vec<Item>,
    pub hover: Option<usize>,
    /// For a question about a transfer: what it says, and the transfer.
    question: Option<(String, Transfer)>,
}

const WIDTH: i32 = 240;
const ITEM: i32 = 28;
const GAP: i32 = 9;

fn item(label: &'static str, keys: &'static str, action: Action) -> Item {
    Item { label, keys, action, checked: false, gap: false }
}

fn group(mut first: Item) -> Item {
    first.gap = true;
    first
}

impl Menu {
    /// For the selected rows.
    fn for_selection(at: (i32, i32), one: bool, folder: bool) -> Self {
        let mut items = Vec::new();
        if one {
            items.push(item("Open", "Enter", Action::Open));
        }
        items.push(group(item("Cut", "Ctrl+X", Action::Cut)));
        items.push(item("Copy", "Ctrl+C", Action::Copy));
        items.push(item("Paste", "Ctrl+V", Action::Paste));
        if one {
            items.push(group(item("Rename", "F2", Action::Rename)));
            items.push(item("Move to Trash", "Delete", Action::Trash));
        } else {
            items.push(group(item("Move to Trash", "Delete", Action::Trash)));
        }
        if one && folder {
            items.push(item("Calculate size", "Ctrl+Space", Action::FolderSize));
        }
        items.push(group(item("New folder", "Ctrl+Shift+N", Action::NewFolder)));
        Self { at, items, hover: None, question: None }
    }

    /// For rows in the Trash.
    fn for_trashed(at: (i32, i32), one: bool) -> Self {
        let mut items = vec![item("Restore", "", Action::Restore)];
        if one {
            items.push(item("Open", "Enter", Action::Open));
        }
        items.push(group(item("Copy", "Ctrl+C", Action::Copy)));
        Self { at, items, hover: None, question: None }
    }

    /// Asks what to do about names already taken.
    fn for_clash(at: (i32, i32), transfer: Transfer) -> Self {
        let title = match transfer.clashes() {
            1 => "A name is already taken".into(),
            n => format!("{n} names are already taken"),
        };
        let items = vec![
            item("Keep both", "", Action::Clash(Policy::KeepBoth)),
            item("Replace", "old to Trash", Action::Clash(Policy::Replace)),
            item("Skip", "", Action::Clash(Policy::Skip)),
            group(item("Cancel", "Esc", Action::Cancel)),
        ];
        // Enter picks the choice that loses nothing.
        Self { at, items, hover: Some(0), question: Some((title, transfer)) }
    }

    pub fn is_question(&self) -> bool {
        self.question.is_some()
    }

    /// For the empty part of the list.
    fn for_folder(at: (i32, i32), browser: &Browser) -> Self {
        let sort = |label, key| Item { checked: browser.sort.key == key, ..item(label, "", Action::Sort(key)) };
        let items = vec![
            item("New folder", "Ctrl+Shift+N", Action::NewFolder),
            item("Paste", "Ctrl+V", Action::Paste),
            item("Select all", "Ctrl+A", Action::SelectAll),
            item("Undo", "Ctrl+Z", Action::Undo),
            group(sort("Sort by name", SortKey::Name)),
            sort("Sort by date modified", SortKey::Modified),
            sort("Sort by type", SortKey::Type),
            sort("Sort by size", SortKey::Size),
            Item { checked: browser.show_hidden, ..group(item("Show hidden files", "Ctrl+H", Action::Hidden)) },
            item("Disk usage", "Ctrl+U", Action::DiskUsage),
            item("Reload", "F5", Action::Reload),
        ];
        Self { at, items, hover: None, question: None }
    }

    /// Draws over what is there, moved as needed to stay inside the window.
    pub fn draw(&self, cv: &mut Canvas<'_>, fonts: &mut Fonts, colors: &Palette, scale: i32, hits: &mut Hits) {
        let s = |v: i32| v * scale;
        let title = if self.question.is_some() { ITEM } else { 0 };
        let height = s(12 + title) + self.items.iter().map(|i| s(ITEM + if i.gap { GAP } else { 0 })).sum::<i32>();
        let x = self.at.0.min(cv.w - s(WIDTH + 4)).max(0);
        let y = self.at.1.min(cv.h - height - s(4)).max(0);
        let body = Rect::new(x, y, s(WIDTH), height);
        cv.fill_rounded_rect(body, s(9) as f32, colors.menu);
        cv.stroke_rounded_rect(body, s(9) as f32, s(1) as f32, colors.selected);
        hits.push(body, Hit::MenuBody);

        let mut top = y + s(6);
        if let Some((text, _)) = &self.question {
            fonts.draw(cv, x + s(14), top + s(19), s(13) as u16, colors.dim, text);
            top += s(ITEM);
        }
        for (index, item) in self.items.iter().enumerate() {
            if item.gap {
                cv.fill_rect(Rect::new(x + s(10), top + s(GAP / 2), s(WIDTH - 20), s(1)), colors.selected);
                top += s(GAP);
            }
            let row = Rect::new(x + s(5), top, s(WIDTH - 10), s(ITEM));
            if self.hover == Some(index) {
                cv.fill_rounded_rect(row, s(6) as f32, colors.selected);
            }
            if item.checked {
                cv.fill_rounded_rect(Rect::new(x + s(12), top + s(11), s(6), s(6)), s(3) as f32, colors.folder);
            }
            fonts.draw(cv, x + s(26), top + s(19), s(13) as u16, colors.text, item.label);
            let width = fonts.measure(s(11) as u16, item.keys).0;
            fonts.draw(cv, x + s(WIDTH - 14) - width, top + s(19), s(11) as u16, colors.dim, item.keys);
            hits.push(row, Hit::MenuItem(index));
            top += s(ITEM);
        }
    }
}

impl App {
    /// A right click, or the Menu key, at this point in physical pixels.
    pub fn open_menu(&mut self, x: i32, y: i32, row: Option<usize>) {
        if self.usage.is_some() || self.browser.loading() {
            return;
        }
        self.rename = None;
        self.press = None;
        self.last_click = None;
        let trash = self.in_trash();
        let menu = match row {
            Some(row) => {
                // A click inside the selection keeps all of it.
                if !self.browser.is_selected(row) {
                    self.browser.select(row);
                }
                let one = self.browser.selection().len() == 1;
                let folder = self.browser.row(row).is_some_and(|e| e.is_dir);
                if trash {
                    Menu::for_trashed((x, y), one)
                } else {
                    Menu::for_selection((x, y), one, folder)
                }
            }
            None => {
                self.browser.clear_marks();
                Menu::for_folder((x, y), &self.browser)
            }
        };
        self.menu = Some(menu);
        self.dirty = true;
    }

    /// Puts the question about taken names in the middle of the window.
    pub fn ask_about_clash(&mut self, transfer: Transfer) {
        let (w, h) = (self.width as i32, self.height as i32);
        let at = ((w - WIDTH) / 2 * self.scale, (h / 2 - 80) * self.scale);
        self.usage = None;
        self.menu = Some(Menu::for_clash(at, transfer));
        self.dirty = true;
    }

    /// Closes the menu and does what item `index` says.
    pub fn choose(&mut self, index: usize) {
        let Some(menu) = self.menu.take() else { return };
        self.dirty = true;
        let Some(item) = menu.items.get(index) else { return };
        match item.action {
            Action::Restore => self.restore(),
            Action::Undo => self.undo(),
            Action::Cancel => {}
            Action::Clash(policy) => {
                if let Some((_, transfer)) = menu.question {
                    self.start("Pasting".into(), true, move |cancel, progress| {
                        transfer.run(Some(policy), cancel, progress)
                    });
                }
            }
            Action::Open => self.activate(),
            Action::Cut => self.take_clip(true),
            Action::Copy => self.take_clip(false),
            Action::Paste => self.paste(),
            Action::Rename => self.start_rename(),
            Action::Trash => self.trash(),
            Action::FolderSize => self.calculate_size(self.browser.selected),
            Action::NewFolder => self.new_folder(),
            Action::SelectAll => self.browser.select_all(),
            Action::Hidden => {
                self.browser.toggle_hidden();
                self.changed();
            }
            Action::Sort(key) => self.sort_by(key),
            Action::DiskUsage => self.open_usage(),
            Action::Reload => self.browser.reload(None),
        }
    }

    /// Returns false for a key the menu does not use, which then closes it.
    pub fn menu_key(&mut self, sym: Keysym) -> bool {
        let Some(menu) = &mut self.menu else { return false };
        let count = menu.items.len();
        self.dirty = true;
        match sym {
            Keysym::Down => menu.hover = Some(menu.hover.map_or(0, |h| (h + 1) % count)),
            Keysym::Up => menu.hover = Some(menu.hover.map_or(count - 1, |h| (h + count - 1) % count)),
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(index) = menu.hover {
                    self.choose(index);
                }
            }
            Keysym::Escape | Keysym::Menu => self.menu = None,
            _ => {
                self.menu = None;
                return false;
            }
        }
        true
    }
}
