use gio::prelude::*;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApplicationInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub executable: String,
    #[serde(default)]
    pub icon_names: Vec<String>,
    #[serde(default)]
    pub startup_wm_class: Option<String>,
    #[serde(default)]
    pub generic_name: String,
    pub keywords: Vec<String>,
    pub categories: Vec<String>,
}

// D-Bus activatable desktop entries can omit Exec. GIO's executable()
// binding assumes a non-null path, while commandline() handles missing Exec.
pub(super) fn executable(app: &gio::AppInfo) -> Option<std::path::PathBuf> {
    command_program(app.commandline().as_deref())
}

/// The command is an argument of its own, so its quotes need no escaping.
fn terminal_arguments(terminal: &Path, command: &str) -> Vec<String> {
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| s.ends_with("/bash") || s.ends_with("/zsh"))
        .unwrap_or_else(|| "/bin/bash".into());
    // Ctrl+C stops the command and not the terminal.
    let script = r#"trap : INT; printf '$ %s\n' "$1"; eval "$1"; trap - INT; exec "$0" -i"#;
    let flag = match terminal.file_name().and_then(|n| n.to_str()) {
        Some("gnome-terminal" | "ptyxis" | "kgx") => Some("--"),
        Some("foot" | "footclient" | "kitty") => None,
        _ => Some("-e"),
    };
    flag.into_iter()
        .chain([shell.as_str(), "-i", "-c", script, shell.as_str(), command])
        .map(str::to_owned)
        .collect()
}

fn command_program(command: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
    gio::glib::shell_parse_argv(command?)
        .ok()?
        .into_iter()
        .next()
        .filter(|program| !program.is_empty())
        .map(std::path::PathBuf::from)
}

pub struct ApplicationManager;

impl ApplicationManager {
    pub fn new() -> Self {
        Self
    }

    /// Discover installed applications that should appear in a launcher.
    pub fn list_applications(&self) -> Result<Vec<ApplicationInfo>, String> {
        let mut applications = Vec::new();

        for app in gio::AppInfo::all() {
            // Respect NoDisplay and desktop visibility rules.
            if !app.should_show() {
                continue;
            }

            let Some(id) = app.id() else {
                continue;
            };

            let name = app.name().to_string();

            if name.trim().is_empty() {
                continue;
            }

            let desktop_info = gio::DesktopAppInfo::new(&id);
            let icon_names = desktop_info
                .as_ref()
                .and_then(|info| info.icon())
                .map(|icon| {
                    if let Some(icon) = icon.downcast_ref::<gio::ThemedIcon>() {
                        icon.names()
                            .into_iter()
                            .map(|name| name.to_string())
                            .collect()
                    } else if let Some(icon) = icon.downcast_ref::<gio::FileIcon>() {
                        icon.file()
                            .path()
                            .map(|path| vec![path.to_string_lossy().into_owned()])
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    }
                })
                .unwrap_or_default();
            applications.push(ApplicationInfo {
                id: id.to_string(),
                name,
                description: app
                    .description()
                    .map(|value| value.to_string())
                    .unwrap_or_default(),
                executable: executable(&app)
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                icon_names,
                startup_wm_class: desktop_info
                    .as_ref()
                    .and_then(|info| info.startup_wm_class())
                    .map(|class| class.to_string()),
                generic_name: desktop_info
                    .as_ref()
                    .and_then(|info| info.generic_name())
                    .map(|name| name.to_string())
                    .unwrap_or_default(),
                keywords: desktop_info
                    .as_ref()
                    .map(|info| {
                        info.keywords()
                            .into_iter()
                            .map(|keyword| keyword.to_string())
                            .collect()
                    })
                    .unwrap_or_default(),
                categories: desktop_info
                    .and_then(|info| info.categories())
                    .map(|categories| {
                        categories
                            .split(';')
                            .filter(|category| !category.is_empty())
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default(),
            });
        }

        // Sort alphabetically for the launcher.
        applications.sort_by_key(|a| a.name.to_lowercase());

        // Remove duplicate desktop IDs.
        applications.dedup_by(|a, b| a.id == b.id);

        Ok(applications)
    }

    /// Launch an installed application using its desktop-file ID.
    pub fn launch_application(&self, desktop_id: &str) -> Result<(), String> {
        self.launch_window(desktop_id, false)
    }

    pub fn launch_window(&self, desktop_id: &str, fresh: bool) -> Result<(), String> {
        if desktop_id.trim().is_empty() {
            return Err("Application ID cannot be empty".into());
        }

        let installed = gio::AppInfo::all();
        let app = installed
            .iter()
            .find(|app| app.id().as_deref() == Some(desktop_id))
            .ok_or_else(|| format!("Application not found: {desktop_id}"))?;

        if !app.should_show() {
            return Err(format!(
                "Application is not available in the launcher: {desktop_id}"
            ));
        }

        // Only plain app launches enter here. Opening files, URLs and desktop
        // actions must still deliver their arguments to the application.
        if !fresh && super::focus::existing(desktop_id, app, &installed).unwrap_or(false) {
            return Ok(());
        }

        if fresh
            && let Some(info) = app.downcast_ref::<gio::DesktopAppInfo>()
            && let Some(action) = info.list_actions().iter().find(|action| {
                matches!(
                    action.to_ascii_lowercase().as_str(),
                    "new-window" | "newwindow"
                )
            })
        {
            info.launch_action(action, None::<&gio::AppLaunchContext>);
            return Ok(());
        }
        app.launch(&[], None::<&gio::AppLaunchContext>)
            .map_err(|error| format!("Failed to launch {}: {}", desktop_id, error))?;

        Ok(())
    }

    /// Open a web address in the default browser.
    pub fn open_url(&self, url: &str) -> Result<(), String> {
        gio::AppInfo::launch_default_for_uri(url, None::<&gio::AppLaunchContext>)
            .map_err(|error| format!("Could not open the browser: {error}"))
    }

    /// Open a terminal in a folder. The command runs in the user's shell, which stays open.
    pub fn open_terminal(
        &self,
        desktop_id: &str,
        folder: &Path,
        command: Option<&str>,
    ) -> Result<(), String> {
        use std::process::{Command, Stdio};
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(format!("Not a folder: {}", folder.display()));
        }
        let program = gio::AppInfo::all()
            .into_iter()
            .find(|app| app.id().as_deref() == Some(desktop_id) && app.should_show())
            .and_then(|app| executable(&app))
            .ok_or_else(|| format!("Application not found: {desktop_id}"))?;
        // Terminals start in the folder that they are started from.
        let mut child = Command::new(&program);
        child.current_dir(folder).env("PWD", folder);
        if let Some(command) = command {
            child.args(terminal_arguments(&program, command));
        }
        child
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map(drop)
            .map_err(|error| format!("Failed to launch {desktop_id}: {error}"))
    }

    /// Open a folder in an installed application. `here` replaces the folder of its
    /// active window, which only Visual Studio Code and its relatives can do.
    pub fn open_folder(&self, desktop_id: &str, folder: &Path, here: bool) -> Result<(), String> {
        if !folder.is_absolute() || !folder.is_dir() {
            return Err(format!("Not a folder: {}", folder.display()));
        }
        let app = gio::AppInfo::all()
            .into_iter()
            .find(|app| app.id().as_deref() == Some(desktop_id) && app.should_show())
            .ok_or_else(|| format!("Application not found: {desktop_id}"))?;
        if here
            && let Some(program) = executable(&app)
            && program
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| matches!(name, "code" | "code-oss" | "codium" | "cursor"))
        {
            use std::process::{Command, Stdio};
            return Command::new(program)
                .arg("--reuse-window")
                .arg(folder)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .map(drop)
                .map_err(|error| format!("Failed to launch {desktop_id}: {error}"));
        }
        if !app.supports_files() && !app.supports_uris() {
            return Err(format!("{} cannot open a folder", app.name()));
        }
        app.launch(
            &[gio::File::for_path(folder)],
            None::<&gio::AppLaunchContext>,
        )
        .map_err(|error| format!("Failed to launch {desktop_id}: {error}"))
    }
}

impl Default for ApplicationManager {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_or_quoted_desktop_commands_are_safe() {
        assert_eq!(command_program(None), None);
        assert_eq!(command_program(Some(Path::new(""))), None);
        assert_eq!(
            command_program(Some(Path::new(r#""/opt/Test App/bin/app" %U"#))).as_deref(),
            Some(Path::new("/opt/Test App/bin/app"))
        );
    }

    #[test]
    fn terminal_commands_keep_their_quotes() {
        let args = terminal_arguments(Path::new("/usr/bin/alacritty"), "printf '%s|' \"a b\" 'c'");
        assert_eq!(args[0], "-e");
        // The last shell ends at once without input.
        let out = std::process::Command::new(&args[1])
            .args(&args[2..])
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        assert!(String::from_utf8_lossy(&out.stdout).contains("a b|c|"));
        assert_ne!(terminal_arguments(Path::new("foot"), "ls")[0], "-e");
    }

    #[test]
    fn application_metadata_without_icon_names_remains_compatible() {
        let application: ApplicationInfo = serde_json::from_str(
            r#"{"id":"rustyfiles.desktop","name":"Rusty Files","description":"","executable":"rustyfiles","keywords":[],"categories":[]}"#,
        )
        .unwrap();
        assert!(application.icon_names.is_empty());
    }
}
