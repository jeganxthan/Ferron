//! Additional v4 suggestions are preview-only. Native commands use the harness.
use ferron_ai::{Desktop, Result};
use serde::{Deserialize, Serialize};
use std::num::NonZeroU8;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub enum Placement {
    FocusMonitor {
        monitor: NonZeroU8,
    },
    MoveMonitor {
        id: u64,
        monitor: NonZeroU8,
    },
    OpenMonitor {
        app: String,
        monitor: NonZeroU8,
    },
    FocusWorkspace {
        workspace: NonZeroU8,
    },
    MoveWorkspace {
        id: u64,
        workspace: NonZeroU8,
    },
    FocusDirection {
        direction: Direction,
        steps: NonZeroU8,
    },
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    Left,
    Right,
}

impl Placement {
    pub fn describe(
        &self,
        d: &mut impl Desktop,
        launch: bool,
        focused: Option<u64>,
    ) -> Result<String> {
        use Placement::*;
        if launch != matches!(self, OpenMonitor { .. }) {
            return Err("Incompatible launch request".into());
        }
        let target = match self {
            MoveMonitor { id, .. } | MoveWorkspace { id, .. } => Some(*id),
            _ => None,
        };
        if focused.is_some() && focused != target {
            return Err("Focus mismatch".into());
        }
        let label = if let Some(id) = target {
            let w = d
                .windows()?
                .into_iter()
                .find(|w| w.id == id && (focused.is_none() || w.focused))
                .ok_or("Window unavailable")?;
            crate::chat::window_names::label(&w, &d.apps()?)
        } else {
            String::new()
        };
        if let FocusMonitor { monitor } | MoveMonitor { monitor, .. } | OpenMonitor { monitor, .. } =
            self
            && usize::from(monitor.get()) > d.outputs()?.len()
        {
            return Err("Monitor unavailable".into());
        }
        Ok(match self {
            FocusMonitor { monitor } => format!("switch to monitor {monitor}"),
            MoveMonitor { monitor, .. } => format!("move {label} to monitor {monitor}"),
            OpenMonitor { app, monitor } => {
                let name = d
                    .apps()?
                    .into_iter()
                    .find(|a| a.id == *app)
                    .ok_or("App unavailable")?
                    .name;
                format!("open {name} on monitor {monitor}")
            }
            FocusWorkspace { workspace } => format!("switch to workspace {workspace}"),
            MoveWorkspace { workspace, .. } => format!("move {label} to workspace {workspace}"),
            FocusDirection { direction, steps } => {
                let side = match direction {
                    Direction::Left => "left",
                    Direction::Right => "right",
                };
                format!("move focus {side} by {steps}")
            }
        })
    }
}
