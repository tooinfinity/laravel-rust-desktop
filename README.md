# laravel-rust-desktop

Desktop integration for Laravel Rust applications using Tauri 2.

> **Development status:** Early development (version `0.1.0`, unpublished).
> This crate is not production-ready and has not been published to crates.io.
> It contains an initial implementation of the v0.1.0 server core, while the
> full v0.1.0 design in `docs/` is not complete yet and the public API may
> change. The feasibility POC lives in `poc/`.

## Overview

`laravel-rust-desktop` provides the Rust-side Tauri 2 desktop integration for
Laravel Rust applications.

- **Laravel Rust** provides the application backend.
- **Tauri 2** provides the desktop runtime and webview shell.
- **laravel-rust-desktop** provides the integration layer between them.

## Current implementation

The crate currently implements the loopback HTTP server core:

- `DesktopConfig` — validates an absolute canonical `app_base_path`, required
  `public`/`resources`/`storage` runtime directories, and the reviewed
  `extra_env`/`database_env` allowlists; builds a fixed isolated Laravel
  environment with a fresh `APP_KEY`; and redacts environment values from
  `Debug` output.
- `DesktopServer::{new, with_routing, start}` — enforces a process-wide
  one-shot start gate after configuration validation, binds `127.0.0.1:0`,
  derives the dynamic `APP_URL`, constructs/boots/initializes logging through
  Laravel Rust public APIs, and serves the resulting Axum router with
  `axum::serve` on Tauri's async runtime. It registers `/up` (rejecting a
  conflicting application route during construction) and accepts an externally
  installed process-global logging subscriber (`AlreadyInstalled`).
- `ServerHandle` — exposes the dynamically assigned `addr`, `base_url`, and
  `origin`; owns the server task; keeps any package-created `LogGuard`
  task-owned; and requests task cancellation (`abort`) when dropped.
- Error types — `DesktopError`, `ConfigError`, `RuntimeError`, and `BootError`
  preserve underlying error sources.

### Deferred / not yet implemented

- **Bounded graceful shutdown and task observation:** `ServerHandle` does not
  yet expose a `shutdown()` method, two-phase graceful drain plus forced
  cancellation, timed shutdown, or `ShutdownError`/`Unconfirmed` handle
  retention. Its server task `JoinHandle` is private, so callers also cannot
  currently await task completion or observe an unexpected Axum exit
  (`RuntimeError::Serve` / `RuntimeError::Task`). Dropping the handle only
  aborts the task; it cannot await or confirm termination. These lifecycle
  APIs are planned for a dedicated lifecycle PR.
- **Readiness polling:** there is no `wait_for_ready` helper. `start()` returns
  after spawning the server and does not wait for `/up` readiness.
- **Tauri integration and WebView hardening:** no setup example, navigation or
  popup guards, CSP, or Tauri IPC allowlisting is provided; applications must
  enforce those requirements themselves.
- **Broader v0.1.0 scope:** persistent SQLite provisioning/migrations,
  background tasks/ticks and database pool shutdown, notifications, tray,
  updater, deep links, authentication, and frontend integrations are not
  implemented.
- **Full error/log secret sanitization (M12):** configuration validation
  redacts values, but framework-derived startup error text is not fully
  sanitized.

## Design documents (v0.1.0 target)

These documents describe the intended v0.1.0 design, including deferred
functionality:

- [`docs/architecture.md`](docs/architecture.md) — target production
  architecture: package boundaries, Laravel Rust / Tauri 2 / WebView
  relationship, boot sequence, explicit Laravel `APP_BASE_PATH`, dynamic
  loopback port allocation, `APP_URL`, server startup/readiness,
  single-start-per-process logging ownership, application-owned WebView
  integration requirements, server task ownership, graceful shutdown,
  configuration (including reviewed database settings), and supported and
  deferred capabilities. Includes a Mermaid lifecycle diagram.
- [`docs/security.md`](docs/security.md) — security model and threat boundaries:
  loopback-only binding, dynamic port allocation, application-owned WebView
  navigation/popup integration requirements, Tauri IPC allowlisting,
  authentication requirements, CSRF, CSP, secret handling, logging, and a
  threat model.
- [`docs/api-design.md`](docs/api-design.md) — proposed smallest public API for
  v0.1.0: `DesktopConfig`, `DesktopServer`, `ServerHandle`, `wait_for_ready`,
  and error types, with ownership, lifecycle, and error behavior for each.

> **Note:** The documents describe the full target design, not all of which is
> implemented yet. In particular, bounded shutdown and `wait_for_ready` are
> documented there but are not currently exposed by this crate. The API and
> behavior are subject to change.

## Feasibility POC

A separate, unpublished feasibility crate lives in `poc/` (`laravel-rust-tauri-poc`).
It proves loopback bind, `Application::into_router()` served with `axum::serve`,
`GET /up` readiness polling, graceful in-flight-request drain, and
application-side Tauri WebView startup on the loopback origin with navigation
restrictions and popup denial (the WebView guards are owned by the application,
not exposed by the package API).

```sh
# Focused lifecycle/security tests (8 tests)
cargo test --manifest-path poc/Cargo.toml
```

## Installation

This crate is unpublished, so installation is not yet available. Once
published, it will be installable with:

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
