# laravel-rust-desktop

Desktop integration for Laravel Rust applications using Tauri 2.

> **Development status:** Early development (version `0.1.0`, unpublished).
> This crate is a design-and-proof-of-concept stage package. It exposes no
> published public API yet; the proposed v0.1.0 API and architecture are
> documented in `docs/`. The feasibility POC lives in `poc/`.

## Overview

`laravel-rust-desktop` is intended to provide the Rust-side Tauri 2 desktop
integration for Laravel Rust applications.

- **Laravel Rust** provides the application backend.
- **Tauri 2** provides the desktop runtime and webview shell.
- **laravel-rust-desktop** provides the integration layer between them.

## Design documents (v0.1.0, not yet implemented)

- [`docs/architecture.md`](docs/architecture.md) — proposed production architecture:
  package boundaries, Laravel Rust / Tauri 2 / WebView relationship, boot
  sequence, explicit Laravel `APP_BASE_PATH`, dynamic loopback port allocation,
  `APP_URL`, server startup/readiness, single-start-per-process logging ownership,
  application-owned WebView integration requirements, server task ownership,
  graceful shutdown, configuration (including reviewed database settings),
  supported and deferred capabilities. Includes a Mermaid lifecycle
  diagram.
- [`docs/security.md`](docs/security.md) — security model and threat boundaries:
  loopback-only binding, dynamic port allocation, application-owned WebView
  navigation/popup integration requirements, Tauri IPC allowlisting,
  authentication requirements, CSRF, CSP, secret handling, logging, and a
  threat model.
- [`docs/api-design.md`](docs/api-design.md) — proposed smallest public API for
  v0.1.0: `DesktopConfig`, `DesktopServer`, `ServerHandle`, `wait_for_ready`,
  and error types, with ownership, lifecycle, and error behavior for each.

> **Important:** The API and behavior described in `docs/` are a design
> proposal. They are **not** implemented in this release and are subject to
> change in the first production-code PR. Do not depend on them as a
> stable API.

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
