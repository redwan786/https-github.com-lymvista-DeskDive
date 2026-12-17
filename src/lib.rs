pub mod audio;
pub mod bench;
pub mod control;
pub mod desktop;
pub mod mcp;
pub mod models;
pub mod overlay;
#[cfg(target_os = "linux")]
pub mod session;
#[cfg(target_os = "macos")]
pub mod settings;
#[rustfmt::skip]
pub mod ui_copy;
