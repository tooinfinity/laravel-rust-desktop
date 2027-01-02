# laravel-rust-desktop

Desktop integration for Laravel Rust applications using Tauri 2.

> **Development status:** Early development (version `0.1.0`, unpublished).
> This crate is not production-ready and has not been published to crates.io.
> It contains the v0.1.0 server core and the Tauri lifecycle facade, while the
> full v0.1.0 design in `docs/` is not complete yet and the public API may
> change. The feasibility POC lives in `poc/`.

## Overview

`laravel-rust-desktop` provides the Rust-side Tauri 2 desktop integration for
Laravel Rust applications.

- **Laravel Rust** provides the application backend.
- **Tauri 2** provides the desktop runtime and webview shell.
- **laravel-rust-desktop** provides the integration layer between them.

## Current implementation

The crate currently implements the loopback HTTP server core and Tauri lifecycle facade:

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
  task-owned; and provides `shutdown()` for bounded graceful shutdown. Dropping
  the handle requests task cancellation (`abort`) as a safety fallback but
  cannot await or confirm termination.
- `wait_for_ready` — polls `GET /up` until the server is ready or a bounded
  timeout expires; distinct from listener binding.
- `TauriServer` — blocking lifecycle facade for synchronous Tauri lifecycle
  locations (`main`, `setup` reached through `run_return`, and code after
  `run_return`). `TauriServer::start` starts the core server and waits for
  readiness on Tauri's global runtime; if readiness fails, it attempts shutdown
  and preserves the cleanup result, including `ShutdownError::Unconfirmed` and
  its still-owned handle. `TauriServer::shutdown` delegates to the core and
  returns `ShutdownError` unchanged. Pre-start (before building Tauri) is the
  recommended pattern; the `setup` pattern has additional Tauri failure paths
  and platform validation limits documented in `docs/api-design.md`.
- Error types — `DesktopError`, `ConfigError`, `RuntimeError`, `BootError`,
  `ShutdownError`, and `TauriStartError` preserve underlying error sources and
  distinguish confirmed from unconfirmed shutdown outcomes.

### Deferred / not yet implemented

- **WebView hardening and Tauri application integration:** the lifecycle facade
  does not create a WebView or install navigation/popup guards, CSP, or Tauri
  IPC allowlisting. Applications must enforce those requirements themselves
  (see `docs/architecture.md` §3.3 and §9, and `docs/security.md`).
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
  `TauriServer`/`TauriStartError`, and error types, with ownership, lifecycle,
  and error behavior for each. It documents the recommended pre-start pattern,
  the alternative `setup` pattern, the blocking-context panic contract, and
  explicit handling of all shutdown outcomes.

> **Note:** The documents describe the full target design, not all of which is
> implemented yet. Bounded shutdown (`ServerHandle::shutdown`), `ShutdownError`,
> `wait_for_ready`, and the `TauriServer` lifecycle facade are implemented in
> this release; see the crate and module documentation for their contracts. The
> remaining deferred capabilities and the public API are subject to change.

## Tauri lifecycle integration

Use `TauriServer` from synchronous application code. The recommended pattern is
to resolve paths and start the server before building Tauri, publish the origin
as read-only state, run Tauri with `run_return()`, and then shut down the server:

```rust
use std::time::Duration;
use laravel_rust_desktop::{DesktopConfig, DesktopServer, ShutdownError, TauriServer};

// Resolve and prepare the runtime root and per-user data directory first.
let config = DesktopConfig {
    app_base_path: absolute_runtime_root,
    extra_env: Vec::new(),
    database_env: Vec::new(),
};
let server = TauriServer::start(DesktopServer::new(config), Duration::from_secs(10))
    .expect("server starts and becomes ready");

let origin = server.origin().clone();
// Build Tauri with read-only `origin` state and run `app.run_return(...)`.
// Create the WebView after readiness with application-owned navigation,
// popup, IPC, CSP, and authentication/CSRF controls.
let exit_code = run_tauri_application(origin);
let failure_code = if exit_code == 0 { 1 } else { exit_code };

match server.shutdown() {
    Ok(()) => std::process::exit(exit_code),
    Err(ShutdownError::Server(error)) => {
        // Termination is confirmed, but report the server error.
        eprintln!("server shutdown reported an error: {error}");
        std::process::exit(failure_code);
    }
    Err(ShutdownError::Unconfirmed { error, server }) => {
        // Termination is not confirmed. Retry from this synchronous context
        // or retain the handle until deliberate nonzero process termination;
        // never report a clean exit.
        eprintln!("server shutdown could not be confirmed: {error}");
        std::mem::forget(server);
        std::process::exit(failure_code);
    }
}
```

If startup fails after the server handle exists, `TauriStartError::Readiness`
carries the same cleanup `Result<(), ShutdownError>`. Handle all three shutdown
outcomes for `cleanup` as shown above.

`TauriServer::start` and `TauriServer::shutdown` block on Tauri's global async
runtime. Call them only from synchronous lifecycle locations, never from inside
an active async task; doing so panics with Tokio's runtime-in-runtime error.
Async code should use `DesktopServer::start().await`,
`wait_for_ready(...).await`, and `ServerHandle::shutdown().await` directly.

Cleanup is application-controlled: the helper attempts cleanup only for a
readiness failure inside `TauriServer::start`; after successful startup, call
`TauriServer::shutdown()` after `run_return()`. Dropping the facade is only an
abort fallback. Tauri restart paths, `run()`, abrupt exits, signals, and panics
do not return through the normal post-`run_return()` path. The facade does not
secure local HTTP, authenticate callers, or restrict what the WebView loads.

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
