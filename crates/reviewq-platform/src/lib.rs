//! Plain functions over the operating system: systemd, the desktop, the browser, the terminal,
//! processes, the standard folders and WSL. Each has one implementation, chosen at run time by
//! the caller.

pub use error::Error;

pub mod browser;
pub mod desktop;
mod error;
pub mod folders;
pub mod process;
pub mod systemd;
pub mod terminal;
pub mod wsl;
