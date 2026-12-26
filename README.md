# laravel-rust-desktop

Desktop integration for Laravel Rust applications using Tauri 2.

> **Development status:** Early development (version `0.1.0`, unpublished).
> This crate currently contains only the initial package scaffold, exposes no
> public API, and does not implement desktop integration yet.

## Overview

`laravel-rust-desktop` is intended to provide the Rust-side Tauri 2 desktop
integration for Laravel Rust applications.

- **Laravel Rust** provides the application backend.
- **Tauri 2** provides the desktop runtime and webview shell.
- **laravel-rust-desktop** will provide the integration layer between them.

This crate does not currently depend on Tauri or Laravel Rust. Integration
work will follow a separate feasibility investigation.

## Installation

Installation is not yet available because this crate has not been published to
crates.io. Once published, it will be installable with:

```sh
cargo add laravel-rust-desktop
```

## Development

Requires Rust 1.85 or newer (Rust 2024 edition).

```sh
cargo check
cargo test
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
```
