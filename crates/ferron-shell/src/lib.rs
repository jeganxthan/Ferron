mod agent;
mod agent_config;
mod dynamic_island;
#[allow(dead_code)] // Shared with Settings and Ferron AI.
#[path = "../../../os/ferron-ai/src/plugin_catalog.rs"]
mod plugin_catalog;
pub mod extension;
pub mod extension_host;
pub mod bar;
pub mod clients;
pub mod clipboard;
pub mod launcher;
pub mod wayland;
