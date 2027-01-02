//! Drag and drop: of the selected files to folders here or to other apps, and
//! of files from other apps onto this window.

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use ferron_ui::gfx::{Canvas, Rect};
use smithay_client_toolkit::data_device_manager::WritePipe;
use smithay_client_toolkit::data_device_manager::data_device::DataDeviceHandler;
use smithay_client_toolkit::data_device_manager::data_offer::{DataOfferHandler, DragOffer};
use smithay_client_toolkit::data_device_manager::data_source::{DataSourceHandler, DragSource};
use smithay_client_toolkit::shell::WaylandSurface;
use smithay_client_toolkit::shm::slot::SlotPool;
use wayland_client::protocol::wl_data_device::WlDataDevice;
use wayland_client::protocol::wl_data_device_manager::DndAction;
use wayland_client::protocol::wl_data_source::WlDataSource;
use wayland_client::protocol::{wl_shm, wl_surface};
use wayland_client::{Connection, QueueHandle};

use crate::paste::Transfer;
use crate::{App, Done, Message, clipboard, describe, view};

const FILES: &str = "text/uri-list";
/// How far the pointer moves, button held, before it is a drag and not a click.
const THRESHOLD: f64 = 8.0;

/// The left button held on a row.
pub struct Press {
    pub at: (f64, f64),
    pub serial: u32,
    pub row: usize,
    /// It was one of several selected: choose only it if no drag follows.
    pub collapse: bool,
}

/// A drag that started here.
pub struct Drag {
    source: DragSource,
    paths: Vec<PathBuf>,
    icon: wl_surface::WlSurface,
    /// Holds the icon's pixels for as long as the drag lasts.
    _pool: Option<SlotPool>,
}

impl Drop for Drag {
    fn drop(&mut self) {
        self.icon.destroy();
    }
}

impl App {
    pub fn drag_motion(&mut self, x: f64, y: f64, qh: &QueueHandle<Self>) {
        let Some(press) = &self.press else { return };
        if (x - press.at.0).hypot(y - press.at.1) < THRESHOLD {
            return;
        }
        let serial = press.serial;
        self.press = None;
        self.last_click = None;
        let paths = self.browser.selection();
        let (Some(manager), Some(device)) = (&self.data_manager, &self.data_device) else {
            return;
        };
        if paths.is_empty() {
            return;
        }
        // Other apps only get to copy, so a drop elsewhere never removes a file.
        let source = manager.create_drag_and_drop_source(qh, [FILES], DndAction::Copy);
        let icon = self.compositor.create_surface(qh);
        source.start_drag(device, self.window.wl_surface(), Some(&icon), serial);
        let pool = self.draw_drag_icon(&icon, &describe(&paths));
        self.drag = Some(Drag {
            source,
            paths,
            icon,
            _pool: pool,
        });
    }

    fn draw_drag_icon(&mut self, surface: &wl_surface::WlSurface, label: &str) -> Option<SlotPool> {
        let scale = self.scale;
        let px = (13 * scale) as u16;
        let w = (self.fonts.measure(px, label).0 + 24 * scale).min(320 * scale);
        let h = 28 * scale;
        let mut pool = SlotPool::new((w * h * 4) as usize, &self.shm).ok()?;
        let (buffer, bytes) = pool
            .create_buffer(w, h, w * 4, wl_shm::Format::Argb8888)
            .ok()?;
        // SAFETY: the slot is page-aligned and only this function writes to it.
        let pixels = unsafe {
            std::slice::from_raw_parts_mut(bytes.as_mut_ptr().cast::<u32>(), bytes.len() / 4)
        };
        pixels.fill(0);
        let mut canvas = Canvas::new(pixels, w, h);
        let rect = Rect::new(0, 0, w, h);
        canvas.fill_rounded_rect(rect, (8 * scale) as f32, self.colors.bar);
        canvas.fill_rounded_rect(rect, (8 * scale) as f32, self.colors.selected);
        self.fonts.draw(
            &mut canvas,
            12 * scale,
            19 * scale,
            px,
            self.colors.text,
            label,
        );
        surface.set_buffer_scale(scale);
        buffer.attach_to(surface).ok()?;
        surface.damage_buffer(0, 0, w, h);
        surface.commit();
        Some(pool)
    }

    /// The folder a drop at this point would go into, if it may go anywhere.
    fn drop_target(&self, x: f64, y: f64) -> Option<PathBuf> {
        if self.usage.is_some() || self.browser.loading() {
            return None;
        }
        let scale = f64::from(self.scale);
        let target = match self.hits.at((x * scale) as i32, (y * scale) as i32) {
            Some(view::Hit::Folder(dir)) => dir.clone(),
            Some(view::Hit::Row(row) | view::Hit::Size(row)) => match self.browser.row(*row) {
                Some(entry) if entry.is_dir => self.browser.dir.join(&entry.name),
                _ => self.browser.dir.clone(),
            },
            _ => self.browser.dir.clone(),
        };
        if let Some(drag) = &self.drag {
            // Not into itself, and not where it already is.
            let pointless = drag
                .paths
                .iter()
                .all(|p| p.parent() == Some(target.as_path()));
            if pointless || drag.paths.iter().any(|p| target.starts_with(p)) {
                return None;
            }
        }
        Some(target)
    }

    fn hover(&mut self, x: f64, y: f64) {
        let Some(offer) = self.offer() else { return };
        let files = offer.with_mime_types(|types| types.iter().any(|t| t == FILES));
        let target = files.then(|| self.drop_target(x, y)).flatten();
        let (mime, action) = match target {
            Some(_) => (Some(FILES.to_owned()), DndAction::Copy),
            None => (None, DndAction::empty()),
        };
        offer.accept_mime_type(offer.serial, mime);
        offer.set_actions(action, action);
        if target != self.drop_hover {
            self.drop_hover = target;
            self.dirty = true;
        }
    }

    fn offer(&self) -> Option<DragOffer> {
        self.data_device.as_ref()?.data().drag_offer()
    }

    /// Moves or copies what was dragged from this window.
    fn drop_own(&mut self, paths: Vec<PathBuf>, into: PathBuf) {
        let copy = self.modifiers.ctrl;
        self.start("Dropping".into(), true, move |cancel, progress| {
            let device =
                |p: Option<&std::path::Path>| p.and_then(|p| fs::metadata(p).ok()).map(|m| m.dev());
            // As other file managers do: move within a drive, copy across drives.
            let moving = !copy && device(paths[0].parent()) == device(Some(&into));
            let mut done = Transfer {
                paths,
                into,
                moving,
                announce: true,
            }
            .run(None, cancel, progress);
            done.select = None;
            done
        });
    }

    /// The list another app sent for a drop has arrived.
    pub fn dropped(&mut self, list: io::Result<Vec<u8>>, into: PathBuf) {
        if let Some(offer) = self.dropping.take() {
            offer.finish();
            offer.destroy();
        }
        let paths = list.map(|l| clipboard::parse(&l));
        self.start(
            "Copying".into(),
            true,
            move |cancel, progress| match paths {
                Ok(paths) if !paths.is_empty() => Transfer {
                    paths,
                    into,
                    moving: false,
                    announce: false,
                }
                .run(None, cancel, progress),
                Ok(_) => Done::from(Err(io::Error::other(
                    "Only local files can be dropped here",
                ))),
                Err(e) => Done::from(Err(e)),
            },
        );
    }
}

impl DataDeviceHandler for App {
    fn enter(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataDevice,
        x: f64,
        y: f64,
        _: &wl_surface::WlSurface,
    ) {
        self.hover(x, y);
    }

    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        self.dirty |= self.drop_hover.take().is_some();
    }

    fn motion(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice, x: f64, y: f64) {
        self.hover(x, y);
    }

    fn selection(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {}

    fn drop_performed(&mut self, conn: &Connection, _: &QueueHandle<Self>, _: &WlDataDevice) {
        let Some(offer) = self.offer() else { return };
        self.dirty = true;
        let Some(into) = self.drop_hover.take() else {
            offer.destroy();
            return;
        };
        if self.running.is_some() {
            self.notice = Some(("Still working; drop again when it finishes".into(), true));
            offer.destroy();
            return;
        }
        // Our own files are already known, and reading them from ourselves
        // would need this thread at both ends of the pipe.
        if let Some(paths) = self.drag.as_ref().map(|d| d.paths.clone()) {
            offer.finish();
            offer.destroy();
            self.drop_own(paths, into);
            return;
        }
        let Ok((mut reader, writer)) = io::pipe() else {
            offer.destroy();
            return;
        };
        offer.inner().receive(FILES.to_owned(), writer.as_fd());
        drop(writer);
        let _ = conn.flush();
        self.dropping = Some(offer);
        let sender = self.sender.clone();
        std::thread::spawn(move || {
            let mut list = Vec::new();
            let result = reader.read_to_end(&mut list).map(|_| list);
            let _ = sender.send(Message::Dropped(result, into));
        });
    }
}

impl DataOfferHandler for App {
    fn source_actions(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }

    fn selected_action(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &mut DragOffer,
        _: DndAction,
    ) {
    }
}

impl App {
    fn end_drag(&mut self, source: &WlDataSource) {
        if self
            .drag
            .as_ref()
            .is_some_and(|d| d.source.inner() == source)
        {
            self.drag = None;
            self.drop_hover = None;
            self.dirty = true;
        }
    }
}

impl DataSourceHandler for App {
    fn accept_mime(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        _: &WlDataSource,
        _: Option<String>,
    ) {
    }

    fn send_request(
        &mut self,
        _: &Connection,
        _: &QueueHandle<Self>,
        source: &WlDataSource,
        _: String,
        pipe: WritePipe,
    ) {
        let Some(drag) = self.drag.as_ref().filter(|d| d.source.inner() == source) else {
            return;
        };
        let list = clipboard::list(&drag.paths);
        let mut file = File::from(OwnedFd::from(pipe));
        // A slow reader must not stall the window.
        std::thread::spawn(move || file.write_all(list.as_bytes()));
    }

    fn cancelled(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.end_drag(source);
    }

    fn dnd_dropped(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource) {}

    fn dnd_finished(&mut self, _: &Connection, _: &QueueHandle<Self>, source: &WlDataSource) {
        self.end_drag(source);
    }

    fn action(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlDataSource, _: DndAction) {}
}

smithay_client_toolkit::delegate_data_device!(App);
