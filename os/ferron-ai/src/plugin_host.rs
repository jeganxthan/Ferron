use crate::plugin_catalog::Plugin;
use serde::Deserialize;
use std::{
    io::Write,
    process::{Command, Stdio},
};
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct Reply {
    pub account: String,
    pub message: String,
    pub error: String,
    pub items: Vec<Item>,
    pub skip: bool,
    /// The items have texts that should be summarized.
    pub summarize: bool,
}
#[derive(Deserialize)]
#[allow(dead_code)] // Settings only shows accounts.
pub struct Item {
    pub title: String,
    pub detail: String,
    #[serde(default)]
    pub text: String,
    /// What "explain the second one" is about, such as "pull request owner/name#12".
    #[serde(default)]
    pub ask: String,
}

pub fn request(
    plugin: &Plugin,
    action: &str,
    fields: &impl serde::Serialize,
    text: &str,
) -> Result<Reply, &'static str> {
    let mut child = Command::new("timeout")
        // A sign-in can wait for the user in the browser.
        .arg(if action == "connect" { "180" } else { "50" })
        .arg(plugin.program()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Cannot start the plugin.")?;
    #[derive(serde::Serialize)]
    struct Request<'a, T> {
        action: &'a str,
        fields: &'a T,
        text: &'a str,
    }
    let mut pipe = child.stdin.take().unwrap();
    let sent = serde_json::to_writer(
        &mut pipe,
        &Request {
            action,
            fields,
            text,
        },
    )
    .is_ok()
        && pipe.write_all(b"\n").is_ok();
    drop(pipe);
    let out = child
        .wait_with_output()
        .map_err(|_| "Plugin stopped unexpectedly.")?;
    if !sent || !out.status.success() {
        return Err("Plugin failed or timed out. Check the connection.");
    }
    serde_json::from_slice(&out.stdout).map_err(|_| "Invalid plugin response.")
}
