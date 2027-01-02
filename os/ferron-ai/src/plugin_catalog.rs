//! Installed manifests are the activation records shared by the shell, Settings and AI.
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, env, fs, path::PathBuf};

pub fn root() -> Result<PathBuf, &'static str> {
    env::var_os("XDG_DATA_HOME")
        .filter(|p| PathBuf::from(p).is_absolute())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|d| d.join("ferron/ai-plugins"))
        .ok_or("Missing data directory.")
}
pub fn target() -> String {
    format!("{}-linux", env::consts::ARCH)
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Asset {
    pub size: usize,
    pub sha256: String,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Field {
    pub id: String,
    pub label: String,
    pub placeholder: String,
    #[serde(default)]
    pub options: Vec<(String, String)>,
    #[serde(default)]
    pub secret: bool,
}
#[derive(Clone, Serialize, Deserialize)]
pub struct Plugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub icon: String,
    /// An SVG in the colors of the service.
    #[serde(default)]
    pub logo: String,
    pub description: String,
    pub hint: String,
    pub example: String,
    pub button: String,
    /// What works before an account is connected. Empty if nothing does.
    #[serde(default)]
    pub without_account: String,
    pub fields: Vec<Field>,
    pub actions: Vec<(String, String)>,
    pub triggers: Vec<String>,
    pub files: BTreeMap<String, Asset>,
}
impl Plugin {
    pub fn valid(&self) -> bool {
        let key = |v: &str| {
            (1..=64).contains(&v.len())
                && v.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        };
        key(&self.id)
            && !self.name.is_empty()
            && self.name.len() < 80
            && self.description.len() < 512
            && self.logo.len() <= 16 * 1024
            && self.fields.len() <= 16
            && self
                .fields
                .iter()
                .all(|f| key(&f.id) && (!f.secret || f.options.is_empty()))
            && !self.actions.is_empty()
            && self.actions.iter().all(|(a, _)| {
                key(a) && !matches!(a.as_str(), "connect" | "disconnect" | "status" | "query")
            })
            && self.files.get(&target()).is_some_and(|a| {
                (1..=32 * 1024 * 1024).contains(&a.size)
                    && a.sha256.len() == 64
                    && a.sha256.bytes().all(|b| b.is_ascii_hexdigit())
            })
    }
    pub fn program(&self) -> Result<PathBuf, &'static str> {
        if !self.valid() {
            return Err("Invalid plugin manifest.");
        }
        Ok(root()?.join("bin").join(&self.files[&target()].sha256))
    }
    pub fn manifest(&self) -> Result<PathBuf, &'static str> {
        if !self.valid() {
            return Err("Invalid plugin manifest.");
        }
        Ok(root()?.join("installed").join(format!("{}.json", self.id)))
    }
    /// Whether this is a later version. Checksums differ between builds of the same version.
    pub fn newer_than(&self, other: &Self) -> bool {
        let parts = |p: &Self| p.version.split('.').map(|n| n.parse().unwrap_or(0)).collect::<Vec<u32>>();
        parts(self) > parts(other)
    }
    pub fn responds(&self, text: &str) -> bool {
        text.split_whitespace().any(|w| {
            self.triggers
                .iter()
                .any(|t| t.eq_ignore_ascii_case(w.trim_matches([',', '?', '!', '.'])))
        })
    }
}
pub fn installed() -> Vec<Plugin> {
    let Ok(dir) =
        root().and_then(|p| fs::read_dir(p.join("installed")).map_err(|_| "Missing directory."))
    else {
        return vec![];
    };
    let mut list: Vec<_> = dir
        .flatten()
        .filter_map(|e| {
            if e.metadata().ok()?.len() > 1024 * 1024 {
                return None;
            }
            let p: Plugin = serde_json::from_slice(&fs::read(e.path()).ok()?).ok()?;
            (p.manifest().ok()? == e.path() && p.program().ok()?.is_file()).then_some(p)
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    list
}
