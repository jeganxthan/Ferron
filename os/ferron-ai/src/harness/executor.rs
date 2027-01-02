use ferron_ai::{Action, Desktop, Mode, Result, Target, dispatch};
use std::time::{Duration, Instant};

pub struct Outcome {
    pub action: Action,
    // None means the compositor doesn't expose enough state to verify the request.
    pub verified: Option<bool>,
    pub windows: Vec<Target>,
}

pub fn execute(d: &mut impl Desktop, action: Action, mode: Mode) -> Result<Outcome> {
    use Action::*;
    let action = dispatch(d, action, mode)?;
    let mut outcome = Outcome {
        action,
        verified: None,
        windows: Vec::new(),
    };
    if matches!(mode, Mode::Preview) {
        return Ok(outcome);
    }
    let id = match outcome.action {
        Focus { id } | Minimize { id } | Floating { id, .. } | Close { id } => id,
        // dispatch already waits for the new column layout.
        Split { .. } => {
            outcome.verified = Some(true);
            return Ok(outcome);
        }
        _ => return Ok(outcome),
    };
    let start = Instant::now();
    loop {
        outcome.windows = d.windows()?;
        let w = outcome.windows.iter().find(|w| w.id == id);
        let done = match outcome.action {
            Focus { .. } => w.is_some_and(|w| w.focused && !w.minimized),
            Minimize { .. } => w.is_some_and(|w| w.minimized),
            Floating { enabled, .. } => w.is_some_and(|w| w.floating == enabled),
            Close { .. } => w.is_none(),
            _ => unreachable!(),
        };
        if done || start.elapsed() >= Duration::from_secs(1) {
            outcome.verified = Some(done);
            return Ok(outcome);
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}
