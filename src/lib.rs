//! Desktop server integration for Laravel Rust applications using Tauri 2.
//!
//! This crate owns the Rust-side loopback HTTP server lifecycle:
//!
//! - [`DesktopConfig`] supplies the required absolute Laravel runtime root and
//!   reviewed environment allowlists.
//! - [`DesktopServer`] validates configuration, binds `127.0.0.1:0`, boots
//!   Laravel Rust through its public APIs, and serves the resulting Axum router
//!   on Tauri's async runtime.
//! - [`ServerHandle`] exposes the dynamically assigned loopback endpoint, owns
//!   the server task, and requests task cancellation when dropped. Bounded
//!   graceful shutdown is deferred to a later lifecycle implementation.
//! - [`DesktopError`] distinguishes configuration, binding, construction, boot,
//!   logging, and runtime failures with typed sources.
//!
//! The crate does not create or secure a WebView, configure Tauri capabilities,
//! provision databases, or implement application authentication.

mod config;
mod error;
mod listener;
mod server;

pub use config::DesktopConfig;
pub use error::{BootError, ConfigError, DesktopError, RuntimeError};
pub use server::{DesktopServer, ServerHandle};
