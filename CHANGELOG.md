# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - Unreleased

### Added

- Initialized the `laravel-rust-desktop` library crate with package metadata,
  crate-level documentation, and a minimal test.
- Added the blocking `TauriServer` lifecycle facade and `TauriStartError` for
  synchronous Tauri lifecycle locations. `TauriServer::start` starts the server
  and waits for readiness on Tauri's global runtime, attempts bounded shutdown
  when readiness fails, and preserves the cleanup result (including any
  `ShutdownError::Unconfirmed` handle). `TauriServer::shutdown` returns the core
  `ShutdownError` unchanged. Pre-start is the recommended integration pattern;
  the `setup` pattern documents its ordering, panic-on-error, and explicit
  cleanup constraints.
- Re-exported `SHUTDOWN_TIMEOUT`.
- Added process-isolated lifecycle, readiness-failure, async-context panic, and
  Tauri mock-runtime setup tests for the lifecycle facade, using Tauri's `test`
  feature as a dev-only dependency.
