use crate::{
    ai::{self, Job},
    market,
    plugin_catalog::{Plugin, installed, target},
    plugin_host::{Reply, request},
};
use cpui::{Color, IconName, Rect, Ui};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env, fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    time::Duration,
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, &'static str>;
const URL: &str = "https://ferronos.github.io/ferron-ai-plugin/v2";
const SOURCE: &str = "FERRON_AI_CATALOG_DIR";
const LIMIT: usize = 1024 * 1024;
#[derive(serde::Deserialize)]
struct Catalog {
    protocol: u8,
    plugins: Vec<Plugin>,
}
fn parse(data: &[u8]) -> Result<Vec<Plugin>> {
    let catalog: Catalog = serde_json::from_slice(data).map_err(|_| "Invalid catalog.")?;
    let mut ids = HashSet::new();
    if catalog.protocol != 2
        || catalog.plugins.len() > 256
        || !catalog
            .plugins
            .iter()
            .all(|p| p.valid() && ids.insert(&p.id))
    {
        return Err("Unsupported plugin catalog.");
    }
    Ok(catalog.plugins)
}
fn cache() -> Result<PathBuf> {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .map(|p| p.join("ferron/ai-plugins/v2"))
        .ok_or("Cannot locate cache.")
}
fn catalog() -> Result<(Vec<Plugin>, bool)> {
    let path = cache()?.join("catalog.json");
    if let Ok(data) = market::download(URL, SOURCE, "catalog.json", LIMIT) {
        let plugins = parse(&data)?;
        let _ = market::store(&path, &data);
        return Ok((plugins, false));
    }
    let data = fs::read(path)
        .map_err(|_| "Catalog unavailable. Check your connection and try Refresh.")?;
    Ok((parse(&data)?, true))
}
fn install(p: &Plugin) -> Result<()> {
    let dest = p.program()?;
    let asset = &p.files[&target()];
    let path = format!("{}/{}", target(), asset.sha256);
    let cached = cache()?.join(&path);
    let valid = |data: &Vec<u8>| {
        data.len() == asset.size && format!("{:x}", Sha256::digest(data)) == asset.sha256
    };
    let data = match fs::read(&cached).ok().filter(valid) {
        Some(data) => data,
        None => {
            let data = market::download(URL, SOURCE, &path, asset.size)
                .map_err(|_| "Plugin download failed.")?;
            if !valid(&data) {
                return Err("Plugin checksum mismatch. Installation cancelled.");
            }
            let _ = market::store(&cached, &data);
            data
        }
    };
    let dir = dest.parent().unwrap();
    let err = |_| "Cannot save plugin.";
    fs::create_dir_all(dir).map_err(err)?;
    let mut tmp = tempfile::NamedTempFile::new_in(dir).map_err(err)?;
    tmp.write_all(&data).map_err(err)?;
    tmp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o700))
        .map_err(err)?;
    tmp.persist(dest).map_err(|_| "Cannot install plugin.")?;
    let bytes = serde_json::to_vec(p).map_err(|_| "Invalid plugin.")?;
    market::store(&p.manifest()?, &bytes).map_err(err)
}

#[derive(Default)]
struct Form {
    id: String,
    values: BTreeMap<String, Zeroizing<String>>,
    selections: BTreeMap<String, String>,
    account: String,
    selected: String,
    reply: Option<Reply>,
    confirm: bool,
    ready: bool,
}
enum Event {
    Catalog(Vec<Plugin>, bool),
    Installed(String),
    Removed,
    Response(Reply),
}
pub struct Plugins {
    browsing: bool,
    available: Vec<Plugin>,
    active: Vec<Plugin>,
    form: Form,
    pending: Option<Job<Event>>,
    status: String,
    offline: bool,
}
impl Default for Plugins {
    fn default() -> Self {
        Self {
            browsing: false,
            available: vec![],
            active: installed(),
            form: Form::default(),
            pending: None,
            status: String::new(),
            offline: false,
        }
    }
}
impl Plugins {
    fn refresh(&mut self) {
        self.status = "Looking for plugins…".into();
        self.pending = Some(ai::spawn(|| {
            catalog().map(|(list, offline)| Event::Catalog(list, offline))
        }));
    }
    fn run(&mut self, p: &Plugin, action: &str) {
        let plugin = p.clone();
        let action = action.to_owned();
        let values = std::mem::take(&mut self.form.values);
        self.form.confirm = false;
        self.form.reply = None;
        self.status = "Working…".into();
        self.pending = Some(ai::spawn(move || {
            let fields: BTreeMap<_, _> = values.iter().map(|(k, v)| (k, v.as_str())).collect();
            request(&plugin, &action, &fields, "").map(Event::Response)
        }));
    }
    fn manage(&mut self, p: &Plugin) {
        self.form = Form {
            id: p.id.clone(),
            selected: p.actions[0].0.clone(),
            ..Default::default()
        };
        self.run(p, "status");
    }
    fn update(&mut self) {
        let Some(event) = ai::poll(&mut self.pending) else {
            return;
        };
        self.status.clear();
        match event {
            Err(e) => self.status = e.into(),
            Ok(Event::Catalog(list, offline)) => {
                self.available = list;
                self.offline = offline;
            }
            Ok(Event::Installed(id)) => {
                self.active = installed();
                self.browsing = false;
                if let Some(p) = self.active.iter().find(|p| p.id == id).cloned() {
                    self.manage(&p);
                }
            }
            Ok(Event::Removed) => {
                self.active = installed();
                self.form = Form::default();
            }
            Ok(Event::Response(r)) => {
                if !r.error.is_empty() {
                    self.status = r.error;
                    return;
                }
                self.form.ready = true;
                self.form.account = r.account.clone();
                self.form.reply = Some(r);
            }
        }
    }
    pub fn show(&mut self, ui: &mut Ui<'_>) -> bool {
        self.update();
        let busy = self.pending.is_some();
        ui.key("ai-plugins", |ui| {
            if self.browsing {
                ui.row().items_center().w_fill().gap(10).children(|ui| {
                    if ui.button("‹ Back").disabled(busy).clicked() {
                        self.browsing = false;
                        self.status.clear();
                    }
                    ui.heading("Plugins").text_size(18).w_fill();
                    if ui.button("Refresh").disabled(busy).clicked() {
                        self.refresh();
                    }
                });
                ui.text(if self.offline {
                    "Offline · Showing cached plugins"
                } else {
                    "Install trusted integrations. Plugins run with your user permissions."
                })
                .muted()
                .text_sm();
                for p in &self.available {
                    let current = self.active.iter().find(|a| a.id == p.id);
                    let same = current.is_some_and(|a| a.program() == p.program());
                    ui.key(&p.id, |ui| {
                        ui.card().w_fill().gap(8).children(|ui| {
                            header(ui, p, |ui| {
                                ui.text(&p.version).muted().text_sm();
                                if ui
                                    .button(if same {
                                        "Installed"
                                    } else if current.is_some() {
                                        "Update"
                                    } else {
                                        "Install"
                                    })
                                    .primary()
                                    .disabled(same || busy)
                                    .clicked()
                                {
                                    let entry = p.clone();
                                    self.status = format!("Installing {}…", p.name);
                                    self.pending = Some(ai::spawn(move || {
                                        install(&entry)?;
                                        Ok(Event::Installed(entry.id))
                                    }));
                                }
                            });
                            ui.text(&p.description).muted().text_sm();
                        })
                    });
                }
                if !busy && self.available.is_empty() && self.status.is_empty() {
                    ui.text("No plugins available for this system.");
                }
            } else {
                ui.card().w_fill().gap(8).children(|ui| {
                    ui.row().items_center().w_fill().children(|ui| {
                        ui.heading("Plugins").text_size(16).w_fill();
                        if ui.button("Browse plugins  ›").disabled(busy).clicked() {
                            self.form = Form::default();
                            self.browsing = true;
                            self.refresh();
                        }
                    });
                    if self.active.is_empty() {
                        ui.text("Connect apps and services to Ferron AI.")
                            .muted()
                            .text_sm();
                    }
                });
                for p in self.active.clone() {
                    ui.key(&p.id, |ui| {
                        ui.card().w_fill().gap(10).children(|ui| {
                            let open = self.form.id == p.id;
                            header(ui, &p, |ui| {
                                if open && !self.form.account.is_empty() {
                                    ui.text("Connected").muted().text_sm();
                                }
                                if ui
                                    .button(if open { "Done" } else { "Manage" })
                                    .disabled(busy)
                                    .clicked()
                                {
                                    if open {
                                        self.form = Form::default();
                                        self.status.clear();
                                    } else {
                                        self.manage(&p);
                                    }
                                }
                            });
                            if self.form.id == p.id && self.pending.is_none() {
                                if !self.form.ready {
                                    if ui.button("Retry").clicked() {
                                        self.run(&p, "status");
                                    }
                                } else if self.form.account.is_empty() {
                                    self.connect(ui, &p);
                                } else {
                                    self.connected(ui, &p);
                                }
                                if let Some(r) = &self.form.reply {
                                    if !r.message.is_empty() {
                                        ui.text(&r.message).text_sm().muted();
                                    }
                                    for item in &r.items {
                                        ui.text(&item.title).text_sm();
                                        ui.text(&item.detail).muted().text_sm();
                                    }
                                }
                            } else {
                                ui.text(&p.description).muted().text_sm();
                            }
                        })
                    });
                }
            }
            if !self.status.is_empty() {
                ui.text(&self.status).muted().text_sm();
            }
        });
        if self.pending.is_some() {
            ui.request_repaint_after(Duration::from_millis(100));
        }
        self.browsing
    }
    fn connect(&mut self, ui: &mut Ui<'_>, p: &Plugin) {
        let mut valid = true;
        for f in &p.fields {
            ui.text(&f.label).text_sm();
            let value = self.form.values.entry(f.id.clone()).or_default();
            let mut changed = false;
            if !f.options.is_empty() {
                let selected = self
                    .form
                    .selections
                    .entry(f.id.clone())
                    .or_insert_with(|| f.options[0].0.clone());
                let old = selected.clone();
                ui.select(selected, &f.options).w_fill();
                changed = old != *selected;
                if changed || !selected.is_empty() {
                    **value = selected.clone();
                }
                if !selected.is_empty() {
                    if changed {
                        for secret in p.fields.iter().filter(|s| s.secret) {
                            self.form.values.remove(&secret.id);
                        }
                    }
                    continue;
                }
            }
            if f.secret {
                ui.text_input(&mut **value)
                    .password()
                    .placeholder(&f.placeholder)
                    .w_fill();
            } else {
                let old = value.to_string();
                ui.text_input(&mut **value)
                    .placeholder(&f.placeholder)
                    .w_fill();
                changed |= old != **value;
            }
            valid &= !value.trim().is_empty();
            if changed {
                for secret in p.fields.iter().filter(|s| s.secret) {
                    self.form.values.remove(&secret.id);
                }
            }
        }
        ui.text(&p.hint).muted().text_sm();
        ui.row().gap(8).children(|ui| {
            if ui.button("Connect").primary().disabled(!valid).clicked() {
                self.run(p, "connect");
            }
            if ui.button("Remove plugin").clicked() {
                let plugin = p.clone();
                self.pending = Some(ai::spawn(move || {
                    let r = request(&plugin, "status", &(), "")?;
                    if !r.account.is_empty() || !r.error.is_empty() {
                        return Err("Disconnect the account first.");
                    }
                    fs::remove_file(plugin.manifest()?).map_err(|_| "Cannot remove plugin.")?;
                    let _ = fs::remove_file(plugin.program()?);
                    Ok(Event::Removed)
                }));
            }
        });
    }
    fn connected(&mut self, ui: &mut Ui<'_>, p: &Plugin) {
        ui.text(&self.form.account);
        ui.text(format!("Try “{}”", p.example)).muted().text_sm();
        ui.row().w_fill().items_center().gap(8).children(|ui| {
            let old = self.form.selected.clone();
            ui.select(&mut self.form.selected, &p.actions).w_fill();
            if old != self.form.selected {
                self.form.reply = None;
            }
            if ui.button(&p.button).primary().clicked() {
                self.run(p, &self.form.selected.clone());
            }
        });
        if self.form.confirm {
            ui.text("Remove this connection from Ferron Passwords?")
                .text_sm();
            ui.row().gap(8).children(|ui| {
                if ui.button("Cancel").clicked() {
                    self.form.confirm = false;
                }
                if ui.button("Disconnect account").clicked() {
                    self.run(p, "disconnect");
                }
            });
        } else if ui.button("Disconnect").clicked() {
            self.form.confirm = true;
        }
    }
}
fn header(ui: &mut Ui<'_>, p: &Plugin, controls: impl FnOnce(&mut Ui<'_>)) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        ui.canvas(34, 34).paint(|paint| {
            paint.rounded(Rect::new(0., 0., 34., 34.), 9., Color::hex(0x237af3));
            paint.icon(
                IconName::ALL
                    .iter()
                    .copied()
                    .find(|i| i.name().eq_ignore_ascii_case(&p.icon))
                    .unwrap_or(IconName::Cpu),
                Rect::new(6., 6., 22., 22.),
                Color::hex(0xffffff),
            );
        });
        ui.heading(&p.name).text_size(16).w_fill();
        controls(ui);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn entry(id: &str) -> serde_json::Value {
        serde_json::json!({"id":id,"name":"Example","version":"1","description":"Example integration","icon":"globe","example":"show example","hint":"","fields":[],"actions":[["list","List"]],"button":"Run","triggers":["example"],"files":{(target()):{"size":10,"sha256":"a".repeat(64)}}})
    }
    #[test]
    fn catalog_supports_new_plugins_and_rejects_duplicate_or_unsafe_entries() {
        let list = |plugins: Vec<serde_json::Value>| {
            parse(
                &serde_json::to_vec(&serde_json::json!({"protocol":2,"plugins":plugins})).unwrap(),
            )
        };
        let p = list(vec![entry("sample")]).unwrap();
        assert!(p[0].responds("Show example!"));
        assert!(list(vec![entry("a"), entry("a")]).is_err());
        assert!(list(vec![entry("../escape")]).is_err());
        let mut bad = entry("wrong");
        bad["files"][target()]["sha256"] = serde_json::json!("../bin");
        assert!(list(vec![bad]).is_err());
    }
}
