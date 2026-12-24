pub mod agent;
pub mod clipboard;
#[cfg(target_os = "linux")]
pub mod clipboard_linux;
pub mod config;
pub mod controller;
pub mod instance;
pub mod keymap;
pub mod link;
pub mod proto;
pub mod secure;

#[cfg(target_os = "macos")]
pub mod capture_macos;
#[cfg(target_os = "macos")]
pub mod clipboard_macos;
#[cfg(target_os = "linux")]
pub mod inject_linux;
