//! Local desktop capabilities. Inventory data never authorizes an action.
mod executor;
pub use executor::execute;
mod launch;
use crate::plugin_catalog::{self, Plugin};
use ferron_ai::{Desktop, Result};
use ferron_ipc::{Action, Workspace, WorkspaceReferenceArg};
pub(crate) use launch::{Started, matches_app};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub fn plugins() -> Vec<Plugin> {
    plugin_catalog::installed()
}

pub fn tools(d: &mut impl Desktop) -> Value {
    let inventory: &[&str] = include!(concat!(env!("OUT_DIR"), "/ipc.rs"));
    let installed:Vec<_>=plugins().into_iter().map(|p| json!({
        "id":p.id,"name":p.name,"description":p.description,"example":p.example,"actions":p.actions
    })).collect();
    json!({
        "ipc_inventory_only":inventory,
        "cli_actions":["open","focus","minimize","maximize","fullscreen","floating","split","volume","brightness","close"],
        "requires_confirmation":["close"],
        "monitor_commands":["focus_monitor","move_to_monitor","open_on_monitor"],
        "workspace_commands":["focus_workspace","move_to_workspace","open_on_workspace"],
        "settings_pages":d.settings_pages().unwrap_or_default(),
        "installed_apps":d.apps().map(|a| a.len()).unwrap_or_default(),
        "plan_steps":["open_app","open_project","open_settings_page","split","focus_workspace","move_to_workspace","window_action","close_last"],
        "plugins":installed
    })
}

pub fn context(d: &mut impl Desktop) -> Result<Value> {
    let windows = d.windows()?;
    let apps: std::collections::BTreeSet<_> =
        windows.iter().filter_map(|w| w.app_id.as_deref()).collect();
    Ok(
        json!({"running_app_ids":apps,"windows":windows,"workspaces":d.workspaces()?,"monitors":d.outputs()?}),
    )
}

// Workspace indices are per-output and can change when empty workspaces disappear.
fn destination(d: &mut impl Desktop, window: Option<u64>, index: u8) -> Result<Workspace> {
    if index == 0 {
        return Err("Workspace numbers start at 1.".into());
    }
    let source = match window {
        Some(id) => Some(
            d.windows()?
                .into_iter()
                .find(|w| w.id == id)
                .and_then(|w| w.workspace)
                .ok_or("Cannot locate the window’s workspace.")?,
        ),
        None => None,
    };
    let all = d.workspaces()?;
    let current = all
        .iter()
        .find(|w| source.map_or(w.is_focused, |id| id == w.id))
        .ok_or("Cannot locate the current workspace.")?;
    all.iter()
        .filter(|w| w.output == current.output && w.idx <= index)
        .max_by_key(|w| w.idx)
        .cloned()
        .ok_or_else(|| "Workspace unavailable.".into())
}

pub fn move_to(d: &mut impl Desktop, id: u64, index: u8) -> Result<u8> {
    workspace(d, Some(id), index)
}
/// Moves a window to the workspace of another one, if it isn't there yet.
pub fn bring(d: &mut impl Desktop, id: u64, workspace: u64) -> Result<()> {
    if d.windows()?
        .iter()
        .any(|w| w.id == id && w.workspace == Some(workspace))
    {
        return Ok(());
    }
    let output = d
        .workspaces()?
        .into_iter()
        .find(|w| w.id == workspace)
        .and_then(|w| w.output);
    d.send(Action::MoveWindowToWorkspace {
        window_id: Some(id),
        reference: WorkspaceReferenceArg::Id(workspace),
        focus: true,
    })?;
    verify_destination(d, Some(id), output.as_deref(), Some(workspace)).map(drop)
}
pub fn focus_workspace(d: &mut impl Desktop, index: u8) -> Result<u8> {
    workspace(d, None, index)
}
fn workspace(d: &mut impl Desktop, window: Option<u64>, index: u8) -> Result<u8> {
    let target = destination(d, window, index)?;
    let reference = WorkspaceReferenceArg::Id(target.id);
    d.send(match window {
        Some(id) => Action::MoveWindowToWorkspace {
            window_id: Some(id),
            reference,
            focus: true,
        },
        None => Action::FocusWorkspace { reference },
    })?;
    verify_destination(d, window, target.output.as_deref(), Some(target.id))
}

pub fn monitor(d: &mut impl Desktop, window: Option<u64>, output: String) -> Result<()> {
    d.send(match window {
        Some(id) => Action::MoveWindowToMonitor {
            id: Some(id),
            output: output.clone(),
        },
        None => Action::FocusMonitor {
            output: output.clone(),
        },
    })?;
    verify_destination(d, window, Some(&output), None).map(|_| ())
}

// Only observations may be retried. Replaying a launch or a move could affect another window.
fn verify_destination(
    d: &mut impl Desktop,
    window: Option<u64>,
    output: Option<&str>,
    target: Option<u64>,
) -> Result<u8> {
    let start = Instant::now();
    loop {
        let location = match window {
            Some(id) => d
                .windows()?
                .iter()
                .find(|w| w.id == id)
                .and_then(|w| w.workspace),
            None => None,
        };
        if let Some(w) = d.workspaces()?.into_iter().find(|w| {
            w.output.as_deref() == output
                && target.is_none_or(|id| id == w.id)
                && if window.is_some() {
                    location == Some(w.id)
                } else {
                    w.is_focused
                }
        }) {
            return Ok(w.idx);
        }
        if start.elapsed() >= Duration::from_secs(1) {
            return Err("I couldn’t verify the destination.".into());
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
