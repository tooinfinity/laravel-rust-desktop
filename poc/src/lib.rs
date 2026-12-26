//! Feasibility POC for serving a Laravel Rust application from Tauri 2.
//!
//! This crate is intentionally isolated from the root `laravel-rust-desktop`
//! package. It exists only to prove server lifecycle and WebView integration.

pub mod app;
pub mod navigation;
pub mod server;
