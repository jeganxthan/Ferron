//! Chooses the web search of Ferron AI.
use crate::ai::{Job, poll, program, spawn, store_key};
use crate::search_config::{self, SERVICES, Search};
use cpui::Ui;
use std::{process::{Command, Stdio}, time::Duration};
use zeroize::Zeroizing;

pub struct Section {
    saved: String,
    chosen: String,
    key: Zeroizing<String>,
    query: String,
    message: String,
    saving: Option<Job<String>>,
    testing: Option<Job<String>>,
}

fn save(service: String, key: Zeroizing<String>) -> Result<String, &'static str> {
    let search = Search { service };
    if !key.trim().is_empty() {
        store_key(search.service().endpoint, &key)?;
    }
    search_config::save(&search).map_err(|_| "Could not save the web search.")?;
    Ok(search.service)
}

fn test(query: String) -> Result<String, &'static str> {
    let out = Command::new(program())
        .args(["search", query.trim()])
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "Install ferron-ai to test the search.")?;
    let ok = out.status.success();
    let reply: serde_json::Value = serde_json::from_slice(if ok { &out.stdout } else { &out.stderr })
        .map_err(|_| "Update ferron-ai to test the search.")?;
    let text = reply[if ok { "results" } else { "error" }].as_str();
    Ok(text.unwrap_or("No good results for that search.").into())
}

impl Section {
    pub fn load() -> Self {
        let saved = search_config::read().service().id.to_owned();
        Self {
            chosen: saved.clone(),
            saved,
            key: Zeroizing::default(),
            query: "Rust programming language".into(),
            message: String::new(),
            saving: None,
            testing: None,
        }
    }

    pub fn show(&mut self, ui: &mut Ui<'_>) {
        if let Some(result) = poll(&mut self.saving) {
            self.message = match result {
                Ok(saved) => {
                    self.saved = saved;
                    "Saved.".into()
                }
                Err(error) => error.into(),
            };
        }
        if let Some(result) = poll(&mut self.testing) {
            self.message = result.unwrap_or_else(String::from);
        }
        let busy = self.saving.is_some() || self.testing.is_some();
        if busy {
            ui.request_repaint_after(Duration::from_millis(100));
        }
        ui.card().w_fill().gap(10).children(|ui| {
            ui.heading("Web search").text_size(16);
            let options: Vec<(String, String)> =
                SERVICES.iter().map(|s| (s.id.to_owned(), s.name.to_owned())).collect();
            let before = self.chosen.clone();
            ui.select(&mut self.chosen, &options).w_fill();
            if before != self.chosen {
                self.key = Zeroizing::default();
                self.message.clear();
            }
            let service = Search { service: self.chosen.clone() }.service();
            if service.endpoint.is_empty() {
                ui.text("Works without an account, but Bing often sends programs unrelated pages. Ferron AI hides those, so some searches find nothing. A search service with a key is more reliable.")
                    .muted()
                    .text_sm();
            } else {
                ui.text("API key");
                let hint = if self.chosen == self.saved { "Saved in Passwords · leave blank to keep" } else { "Paste your key" };
                ui.text_input(&mut *self.key).password().placeholder(hint).w_fill();
                ui.text(format!("Get a key at {}. Your searches go to {}.", service.site, service.name))
                    .muted()
                    .text_sm();
            }
            let changed = self.chosen != self.saved || !self.key.trim().is_empty();
            ui.row().w_fill().gap(10).items_center().children(|ui| {
                if ui.button(if self.saving.is_some() { "Saving…" } else { "Save search" }).disabled(busy || !changed).clicked() {
                    let (service, key) = (self.chosen.clone(), std::mem::take(&mut self.key));
                    self.message.clear();
                    self.saving = Some(spawn(move || save(service, key)));
                    ui.request_repaint();
                }
                ui.text_input(&mut self.query).placeholder("Try a search").w_fill();
                if ui
                    .button(if self.testing.is_some() { "Searching…" } else { "Test" })
                    .disabled(busy || changed || self.query.trim().is_empty())
                    .clicked()
                {
                    let query = self.query.clone();
                    self.message.clear();
                    self.testing = Some(spawn(move || test(query)));
                    ui.request_repaint();
                }
            });
            if !self.message.is_empty() {
                ui.text(&self.message).text_sm();
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cpui::{App, Offscreen, Theme};

    struct Page(Section);
    impl App for Page {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().p(16).gap(12).children(|ui| self.0.show(ui));
        }
    }

    /// Set FERRON_PANEL_PREVIEW to a directory to look at the card.
    #[test]
    fn looking_at_a_service_saves_and_searches_nothing() {
        for service in &SERVICES {
            let mut section = Section::load();
            section.saved = SERVICES[0].id.into();
            section.chosen = service.id.into();
            let mut page = Page(section);
            let mut target = Offscreen::new(640., 320., 1.5).unwrap();
            let mut ctx = cpui::Context::new(Theme::dark());
            for _ in 0..3 {
                ctx.frame(&mut target, &mut page);
            }
            assert!(page.0.saving.is_none() && page.0.testing.is_none());
            if let Ok(dir) = std::env::var("FERRON_PANEL_PREVIEW") {
                let mut image = b"P6 960 480 255\n".to_vec();
                for pixel in &target.snapshot().pixels {
                    image.extend(&pixel.to_be_bytes()[1..]);
                }
                std::fs::write(std::path::Path::new(&dir).join(format!("search-{}.ppm", service.id)), image).unwrap();
            }
        }
    }
}
