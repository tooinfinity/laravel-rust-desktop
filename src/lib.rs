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
//!   the server task, and provides bounded graceful shutdown via
//!   [`ServerHandle::shutdown`]. Dropping the handle requests task cancellation
//!   as a safety fallback but cannot await or confirm termination.
//! - [`wait_for_ready`] polls the health endpoint until the application is
//!   actually serving, distinct from listener binding.
//! - [`DesktopError`] distinguishes configuration, binding, construction, boot,
//!   logging, and runtime failures with typed sources.
//! - [`ShutdownError`] reports confirmed or unconfirmed shutdown outcomes.
//!
//! The crate does not create or secure a WebView, configure Tauri capabilities,
//! provision databases, or implement application authentication.

mod config;
mod error;
mod listener;
mod server;

pub use config::DesktopConfig;
pub use error::{BootError, ConfigError, DesktopError, RuntimeError, ShutdownError};
pub use server::{DesktopServer, ServerHandle, wait_for_ready};
