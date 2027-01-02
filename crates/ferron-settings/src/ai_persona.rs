//! The name and the system prompt of Ferron AI.
use crate::persona::{self, CUSTOM, CUSTOM_LIMIT, NAME_LIMIT, Persona, STYLES};
use cpui::Ui;

pub struct Section {
    saved: Persona,
    edit: Persona,
    message: String,
}

impl Section {
    pub fn load() -> Self {
        let saved = persona::read();
        Self { edit: saved.clone(), saved, message: String::new() }
    }

    pub fn show(&mut self, ui: &mut Ui<'_>) {
        let before = self.edit.clone();
        ui.card().w_fill().gap(10).children(|ui| {
            ui.heading("Personality").text_size(16);
            ui.text("What should Ferron AI call you?");
            ui.text_input(&mut self.edit.name).placeholder("No name").w_fill();
            ui.text("System prompt");
            let mut options: Vec<(String, String)> =
                STYLES.iter().map(|s| (s.id.to_owned(), s.name.to_owned())).collect();
            options.push((CUSTOM.into(), "Write my own".into()));
            ui.select(&mut self.edit.style, &options).w_fill();
            if self.edit.style == CUSTOM {
                // Start from the prompt that was chosen before.
                if before.style != CUSTOM && self.edit.custom.trim().is_empty() {
                    self.edit.custom = before.prompt();
                }
                ui.textarea(&mut self.edit.custom)
                    .placeholder("You are a helpful assistant who…")
                    .w_fill();
            } else {
                ui.text(self.edit.prompt()).muted().text_sm();
            }
            let problem = if self.edit.name.trim().chars().count() > NAME_LIMIT {
                "Use a shorter name."
            } else if self.edit.style == CUSTOM && self.edit.custom.trim().is_empty() {
                "Write a prompt first."
            } else if self.edit.custom.trim().chars().count() > CUSTOM_LIMIT {
                "Use at most 2,000 characters."
            } else {
                ""
            };
            if self.edit != before {
                self.message.clear();
            }
            ui.row().w_fill().gap(10).items_center().children(|ui| {
                if ui
                    .button("Save personality")
                    .disabled(self.edit == self.saved || !problem.is_empty())
                    .clicked()
                {
                    self.message = match persona::save(&self.edit) {
                        Ok(()) => {
                            self.saved = self.edit.clone();
                            "Saved. Your next question uses it.".into()
                        }
                        Err(error) => format!("Could not save it: {error}"),
                    };
                }
                let note = if problem.is_empty() { self.message.as_str() } else { problem };
                if !note.is_empty() {
                    ui.text(note).muted().text_sm();
                }
            });
            ui.text("The name and the prompt go to your reasoning model with every question.")
                .muted()
                .text_sm();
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
    fn both_kinds_of_prompt_are_shown() {
        for (name, style) in [("preset", "assistant"), ("custom", CUSTOM)] {
            let saved = Persona { style: "assistant".into(), ..Default::default() };
            let edit = Persona { style: style.into(), custom: STYLES[1].prompt.into(), ..saved.clone() };
            let mut page = Page(Section { saved, edit, message: String::new() });
            let mut target = Offscreen::new(640., 400., 1.5).unwrap();
            let mut ctx = cpui::Context::new(Theme::dark());
            for _ in 0..3 {
                ctx.frame(&mut target, &mut page);
            }
            assert_eq!(page.0.edit.style, style);
            if let Ok(dir) = std::env::var("FERRON_PANEL_PREVIEW") {
                let mut image = b"P6 960 600 255\n".to_vec();
                for pixel in &target.snapshot().pixels {
                    image.extend(&pixel.to_be_bytes()[1..]);
                }
                std::fs::write(std::path::Path::new(&dir).join(format!("persona-{name}.ppm")), image).unwrap();
            }
        }
    }
}
