use crate::{
    ai::{self, Job},
    market,
    plugin_catalog::{Plugin, installed, target},
    plugin_host::{Reply, request},
};
use cpui::{Bitmap, Color, IconName, Rect, Ui};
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

/// Who is signed in, or why it is unknown.
type Account = std::result::Result<String, String>;
#[derive(Default)]
struct Form {
    id: String,
    values: BTreeMap<String, Zeroizing<String>>,
    selections: BTreeMap<String, String>,
    confirm: bool,
}
enum Event {
    Catalog(Vec<Plugin>, bool),
    Installed(String),
    Removed,
    /// The signed-in account of every installed plugin, or why it is unknown.
    Accounts(BTreeMap<String, Account>),
    Connected(Reply),
}
pub struct Plugins {
    browsing: bool,
    available: Vec<Plugin>,
    active: Vec<Plugin>,
    form: Form,
    accounts: Option<BTreeMap<String, Account>>,
    logos: BTreeMap<String, Option<Bitmap>>,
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
            accounts: None,
            logos: BTreeMap::new(),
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
    fn check_accounts(&mut self) {
        let active = self.active.clone();
        self.pending = Some(ai::spawn(move || {
            let accounts = active.iter().map(|p| {
                let account = match request(p, "status", &(), "") {
                    Ok(r) if r.error.is_empty() => Ok(r.account),
                    // Without fields nothing is saved in Ferron Passwords.
                    Ok(r) if p.fields.is_empty() => Err(r.error),
                    Ok(_) => Err("Unlock Ferron Passwords to see the account.".into()),
                    Err(error) => Err(error.into()),
                };
                (p.id.clone(), account)
            });
            Ok(Event::Accounts(accounts.collect()))
        }));
    }
    fn sign_in(&mut self, p: &Plugin) {
        let plugin = p.clone();
        let values = std::mem::take(&mut self.form.values);
        self.status = format!("Connecting {}…", p.name);
        self.pending = Some(ai::spawn(move || {
            let fields: BTreeMap<_, _> = values.iter().map(|(k, v)| (k, v.as_str())).collect();
            request(&plugin, "connect", &fields, "").map(Event::Connected)
        }));
    }
    /// Deletes the saved account first, so no password is left behind.
    fn remove(&mut self, p: &Plugin) {
        let plugin = p.clone();
        self.status = format!("Removing {}…", p.name);
        self.pending = Some(ai::spawn(move || {
            let gone = match request(&plugin, "disconnect", &(), "") {
                Ok(reply) => reply.error.is_empty(),
                // A broken plugin cannot delete its own account.
                Err(_) => std::process::Command::new("secret-tool")
                    .args(["clear", "application", "ferron-ai-plugin", "plugin", &plugin.id])
                    .status()
                    .is_ok_and(|status| status.success()),
            };
            if !gone {
                return Err("Unlock Ferron Passwords, then remove the plugin again.");
            }
            fs::remove_file(plugin.manifest()?).map_err(|_| "Cannot remove plugin.")?;
            let _ = fs::remove_file(plugin.program()?);
            Ok(Event::Removed)
        }));
    }
    fn update(&mut self) {
        let Some(event) = ai::poll(&mut self.pending) else {
            return;
        };
        self.status.clear();
        match event {
            Err(e) => self.status = e.into(),
            Ok(Event::Catalog(list, offline)) => {
                for old in &mut self.active {
                    // Logos may change without a new version.
                    if let Some(new) = list.iter().find(|p| p.id == old.id && p.version == old.version && p.logo != old.logo) {
                        old.logo = new.logo.clone();
                        if let (Ok(path), Ok(data)) = (old.manifest(), serde_json::to_vec(old)) {
                            let _ = market::store(&path, &data);
                        }
                    }
                }
                self.available = list;
                self.offline = offline;
            }
            Ok(Event::Installed(id)) => {
                self.active = installed();
                self.accounts = None;
                self.browsing = false;
                self.form = Form { id, ..Default::default() };
            }
            Ok(Event::Removed) => {
                self.active = installed();
                self.accounts = None;
                self.form = Form::default();
            }
            Ok(Event::Accounts(accounts)) => self.accounts = Some(accounts),
            Ok(Event::Connected(r)) => {
                if !r.error.is_empty() {
                    self.status = r.error;
                    return;
                }
                self.accounts.get_or_insert_default().insert(self.form.id.clone(), Ok(r.account));
                self.form = Form::default();
            }
        }
    }
    pub fn show(&mut self, ui: &mut Ui<'_>) -> bool {
        self.update();
        if self.accounts.is_none() && self.pending.is_none() {
            self.check_accounts();
        }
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
                for p in &self.available.clone() {
                    let current = self.active.iter().find(|a| a.id == p.id);
                    let same = current.is_some_and(|a| !p.newer_than(a));
                    let current = current.is_some();
                    ui.key(&p.id, |ui| {
                        ui.card().w_fill().gap(8).children(|ui| {
                            header(ui, p, self.logo(p).as_ref(), |ui| {
                                ui.text(&p.version).muted().text_sm();
                                if ui
                                    .button(if same {
                                        "Installed"
                                    } else if current {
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
                        ui.card().w_fill().gap(10).children(|ui| self.card(ui, &p, busy))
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
    fn logo(&mut self, p: &Plugin) -> Option<Bitmap> {
        self.logos.entry(p.logo.clone()).or_insert_with(|| crate::app_icons::svg(p.logo.as_bytes())).clone()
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
            if ui.button("Cancel").clicked() {
                self.form = Form::default();
                self.status.clear();
            }
            if ui.button("Connect").primary().disabled(!valid).clicked() {
                self.sign_in(p);
            }
        });
    }
    fn card(&mut self, ui: &mut Ui<'_>, p: &Plugin, busy: bool) {
        let account = self.accounts.as_ref().and_then(|a| a.get(&p.id)).cloned();
        let signed_in = matches!(&account, Some(Ok(a)) if !a.is_empty());
        let missing = matches!(&account, Some(Ok(a)) if a.is_empty());
        let open = self.form.id == p.id;
        header(ui, p, self.logo(p).as_ref(), |ui| {
            ui.text("Installed").muted().text_sm();
            if missing && !open && !p.fields.is_empty() && ui.button("Connect").primary().disabled(busy).clicked() {
                self.form = Form { id: p.id.clone(), ..Default::default() };
            }
            if !(open && self.form.confirm) && ui.button("Remove").disabled(busy).clicked() {
                self.form = Form { id: p.id.clone(), confirm: true, ..Default::default() };
            }
        });
        if open && self.form.confirm {
            let account = if p.fields.is_empty() { "" } else { " This also deletes its saved account from Ferron Passwords." };
            ui.text(format!("Remove {}?{account}", p.name)).text_sm();
            ui.row().gap(8).children(|ui| {
                if ui.button("Cancel").disabled(busy).clicked() {
                    self.form = Form::default();
                }
                if ui.button(format!("Remove {}", p.name)).danger().disabled(busy).clicked() {
                    self.remove(p);
                }
            });
            return;
        }
        match &account {
            Some(Ok(account)) if signed_in => {
                ui.text(format!("Connected as {account}")).text_sm();
                ui.text(format!("Ask the Dynamic Island: “{}”", p.example)).muted().text_sm();
            }
            Some(Ok(_)) if open && !busy => self.connect(ui, p),
            Some(Ok(_)) => {
                let basics = p.without_account.as_str();
                ui.text(if basics.is_empty() { "Connect an account to use it." } else { basics }).muted().text_sm();
            }
            Some(Err(error)) => {
                ui.row().items_center().w_fill().gap(8).children(|ui| {
                    ui.text(error).muted().text_sm().w_fill();
                    if ui.button("Retry").disabled(busy).clicked() {
                        self.accounts = None;
                    }
                });
            }
            None => {
                ui.text(&p.description).muted().text_sm();
            }
        }
    }
}
fn header(ui: &mut Ui<'_>, p: &Plugin, logo: Option<&Bitmap>, controls: impl FnOnce(&mut Ui<'_>)) {
    ui.row().w_fill().gap(10).items_center().children(|ui| {
        if let Some(logo) = logo {
            ui.image(logo).size(30, 30).alt(&p.name);
        } else { ui.canvas(30, 30).paint(|paint| {
            paint.rounded(Rect::new(0., 0., 30., 30.), 8., Color::hex(0x3a3a40));
            paint.icon(
                IconName::ALL
                    .iter()
                    .copied()
                    .find(|i| i.name().eq_ignore_ascii_case(&p.icon))
                    .unwrap_or(IconName::Cpu),
                Rect::new(6., 6., 18., 18.),
                Color::hex(0xffffff),
            );
        }); }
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
    struct Page(Plugins);
    impl cpui::App for Page {
        fn ui(&mut self, ui: &mut Ui<'_>) {
            ui.column().w_fill().p(16).gap(12).children(|ui| {
                self.0.show(ui);
            });
        }
    }
    /// Set FERRON_PANEL_PREVIEW to a directory to look at the cards.
    #[test]
    fn installed_plugin_shows_its_account_and_never_its_content() {
        for (name, account, confirm) in [
            ("connected", Ok("you@example.org"), false),
            ("remove", Ok("you@example.org"), true),
            ("new", Ok(""), false),
            ("locked", Err("Unlock Ferron Passwords to see the account."), false),
        ] {
            let mut plugin: Plugin = serde_json::from_value(entry("sample")).unwrap();
            plugin.name = "Mail".into();
            plugin.icon = "mail".into();
            let mut plugins = Plugins { active: vec![plugin], ..Default::default() };
            plugins.active.truncate(1);
            plugins.accounts = Some([("sample".into(), account.map(str::to_owned).map_err(str::to_owned))].into());
            if confirm {
                plugins.form = Form { id: "sample".into(), confirm, ..Default::default() };
            }
            let mut page = Page(plugins);
            let mut target = cpui::Offscreen::new(640., 260., 1.5).unwrap();
            let mut ctx = cpui::Context::new(cpui::Theme::dark());
            for _ in 0..3 {
                ctx.frame(&mut target, &mut page);
            }
            // Looking at a card starts no plugin.
            assert!(page.0.pending.is_none());
            if let Ok(dir) = env::var("FERRON_PANEL_PREVIEW") {
                let mut image = b"P6 960 390 255\n".to_vec();
                for pixel in &target.snapshot().pixels {
                    image.extend(&pixel.to_be_bytes()[1..]);
                }
                fs::write(PathBuf::from(dir).join(format!("plugin-{name}.ppm")), image).unwrap();
            }
        }
    }
    /// Shows the catalog in FERRON_AI_CATALOG_DIR, if there is one.
    #[test]
    fn logos_replace_the_plain_icon() {
        let mut logo = entry("sample");
        logo["logo"] = serde_json::json!(r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill="#f00" d="M0 0h24v24H0z"/></svg>"##);
        let logo: Plugin = serde_json::from_value(logo).unwrap();
        let plain: Plugin = serde_json::from_value(entry("plain")).unwrap();
        let mut plugins = Plugins { active: vec![], browsing: true, ..Default::default() };
        assert!(plugins.logo(&logo).is_some() && plugins.logo(&plain).is_none());
        let (Ok(source), Ok(dir)) = (env::var(SOURCE), env::var("FERRON_PANEL_PREVIEW")) else { return };
        plugins.available = parse(&fs::read(PathBuf::from(source).join("catalog.json")).unwrap()).unwrap();
        plugins.active = plugins.available[1..3].to_vec();
        plugins.accounts = Some(BTreeMap::new());
        let mut page = Page(plugins);
        for name in ["catalog", "installed"] {
            page.0.browsing = name == "catalog";
            let mut target = cpui::Offscreen::new(640., 620., 1.5).unwrap();
            let mut ctx = cpui::Context::new(cpui::Theme::dark());
            for _ in 0..3 {
                ctx.frame(&mut target, &mut page);
            }
            let mut image = b"P6 960 930 255\n".to_vec();
            for pixel in &target.snapshot().pixels {
                image.extend(&pixel.to_be_bytes()[1..]);
            }
            fs::write(PathBuf::from(&dir).join(format!("plugin-{name}.ppm")), image).unwrap();
        }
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
        // Another build of the same version is no update.
        let version = |v: &str, sum: &str| {
            let mut p = entry("sample");
            p["version"] = serde_json::json!(v);
            p["files"][target()]["sha256"] = serde_json::json!(sum.repeat(64));
            list(vec![p]).unwrap().remove(0)
        };
        let installed = version("1.9.0", "a");
        assert!(!version("1.9.0", "b").newer_than(&installed) && !version("1.8.9", "b").newer_than(&installed));
        assert!(version("1.10.0", "b").newer_than(&installed) && version("1.9.1", "a").newer_than(&installed));
    }
}
