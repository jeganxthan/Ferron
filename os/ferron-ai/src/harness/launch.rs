use ferron_ai::{Desktop, Result, Target};
use std::time::{Duration, Instant};
/// A command that ran before its sentence was finished.
#[derive(Clone)]
pub(crate) struct Started {
    /// The app or phrase, to notice when the text changed.
    pub(crate) key: String,
    pub(crate) before: Vec<u64>,
    pub(crate) fresh: bool,
    pub(crate) class: Option<String>,
    pub(crate) at: Instant,
    /// The requested tab and where the window went.
    pub(crate) tab: Option<(u8, u8)>,
    pub(crate) reply: String,
}

impl Started {
    pub(crate) fn launch(d: &mut impl Desktop, app: &str) -> Result<Self> {
        Self::start(d, app, false)
    }

    pub(crate) fn start(d: &mut impl Desktop, app: &str, fresh: bool) -> Result<Self> {
        let entry = d
            .apps()?
            .into_iter()
            .find(|a| a.id == app)
            .ok_or("That app is no longer installed.")?;
        let before = d.windows()?.iter().map(|w| w.id).collect();
        if fresh {
            d.launch_new(app)?;
        } else {
            d.launch(app)?;
        }
        Ok(Self {
            key: app.into(),
            fresh,
            class: entry.startup_wm_class,
            before,
            at: Instant::now(),
            tab: None,
            reply: String::new(),
        })
    }

    pub(crate) fn wait(&self, d: &mut impl Desktop, limit: Duration) -> Result<Option<u64>> {
        loop {
            if let Some(window) = self.window(d, true)? {
                return Ok(Some(window.id));
            }
            if self.at.elapsed() >= limit {
                return Ok(None);
            }
            std::thread::sleep(Duration::from_millis(60));
        }
    }

    /// The window that belongs to this launch. Some apps only focus the one they have.
    pub(crate) fn window(&self, d: &mut impl Desktop, patient: bool) -> Result<Option<Target>> {
        let windows: Vec<_> = d
            .windows()?
            .into_iter()
            .filter(|w| {
                matches_app(&self.key, w)
                    || self
                        .class
                        .as_deref()
                        .is_some_and(|class| matches_app(class, w))
            })
            .collect();
        if let Some(new) = windows.iter().find(|w| !self.before.contains(&w.id)) {
            return Ok(Some(new.clone()));
        }
        if self.fresh || patient && self.at.elapsed() < Duration::from_millis(1500) {
            return Ok(None);
        }
        Ok(windows.into_iter().find(|w| w.focused))
    }
}

pub(crate) fn matches_app(app: &str, w: &Target) -> bool {
    let id = app.trim_end_matches(".desktop");
    let alias = match id {
        "org.mozilla.firefox" => "firefox",
        "vscode" => "code",
        "rustyfiles" => "com.rustyfiles.linux",
        "ferron-settings-cpui" => "ferron-settings",
        _ => id,
    };
    w.app_id
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case(id) || v.eq_ignore_ascii_case(alias))
}
