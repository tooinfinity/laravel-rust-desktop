# Public API design: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Target design proposal — this document itself contains no production code. See “Implementation status” below for the subset currently implemented.

---

## 1. Purpose

This document proposes the **smallest reasonable public API** for `laravel-rust-desktop` v0.1.0. It is the Rust-side integration layer that lets a Tauri 2 desktop app boot a Laravel Rust application over loopback HTTP and serve it to a local WebView.

The API is deliberately minimal: one configuration type, one entry point, one server-handle type, one readiness helper, and a two-type error model (`DesktopError`, `ShutdownError`). Every public item is justified by ownership, lifetime, and lifecycle concerns. This document describes the full **target v0.1.0 API**; see §1.1 for what is implemented today and which parts are deferred to a future lifecycle PR. Signatures are illustrative and subject to change.

### 1.1 Implementation status (current release)

The current crate implements the server-core subset of this proposal:

- `DesktopConfig` validation and isolated environment construction.
- `DesktopServer::{new, with_routing, start}` with loopback binding (`127.0.0.1:0`), dynamic `APP_URL`, and Laravel Rust construction/boot/logging.
- `ServerHandle::{addr, base_url, origin}` for dynamic endpoint discovery, task ownership, and cancellation-on-drop (`Drop` aborts the server task and does not await or confirm termination).
- Typed startup/runtime errors (`DesktopError`, `ConfigError`, `RuntimeError`, `BootError`); the illustrative error shapes in this document differ in places from the current implementation.

**Not yet implemented (future lifecycle PR):** bounded graceful shutdown (`ServerHandle::shutdown()`, two-phase graceful drain plus forced cancellation, `ShutdownError` and `Unconfirmed` handle retention), observable server-task completion/error reporting (awaiting the task or inspecting an unexpected Axum exit through `RuntimeError::Serve` / `RuntimeError::Task`), and readiness polling (`wait_for_ready`). The current `ServerHandle` has **no** `shutdown()` method, its task `JoinHandle` is private, and there is no `ShutdownError` or `wait_for_ready`. Sections and examples below that use those APIs describe the future target design, not the current release.

The crate owns the server lifecycle only. It does **not** create or manage the WebView; WebView navigation restrictions, popup denial, Tauri configuration, CSP headers, and application authentication/CSRF are mandatory **application integration requirements** (see `docs/architecture.md` §3.3 and §9; `docs/security.md` §5.4–§5.8).

---

## 2. Design constraints and evaluation criteria

The API is evaluated against these criteria (each addressed per type/method in §4):

| Criterion | Question |
|-----------|----------|
| Application resource paths | How is the Laravel base path resolved independently of the process working directory? |
| Ownership and lifetime management | Who owns the server task, the `LogGuard`, and the shutdown signal? When are they dropped? |
| Laravel application construction and boot | How are `try_create()`, `boot()`, `init_logging()`, `into_router()` sequenced? |
| Server startup and readiness | How is the server started, and how does a caller know it is ready to serve? |
| Dynamic endpoint discovery | How does a caller learn the bound `APP_URL`/`origin`? |
| Configuration | What is configurable vs. fixed by the package (loopback-only, production defaults)? |
| Error handling | What errors are surfaced, how are they distinguished, and who owns resources on failure? |
| Shutdown semantics | Is shutdown bounded? What happens on double timeout / unconfirmed termination? |
| Tauri integration | Which runtime owns the event loop? How does Tauri exit coordinate with server shutdown? |
| Async runtime compatibility | Does the API force a Tokio runtime, or run on Tauri's? |
| Testability | Can binding, boot, serving, readiness, and shutdown be tested in isolation? |

### 2.1 Non-goals for v0.1.0

The API does **not** provide:
- A public `serve(listener, router)` replacement for Laravel Rust's native server (no framework parity; see `docs/architecture.md` §11).
- Connection limits, idle timeout, body timeout/`408`, forced shutdown cutoff, background-task/tick/DB shutdown coordination (all unavailable from Laravel Rust 0.6.0 public APIs).
- Authentication primitives, CSRF helpers, TLS, or Unix-domain socket support.
- A WebView creation or Tauri integration API. The application owns WebView creation and must configure navigation restrictions, popup denial, and Tauri hardening itself; the package cannot enforce them (`docs/architecture.md` §9).
- Mobile support or a `#[tokio::main]`-based runtime.
- Multiple or restartable `DesktopServer` instances within one process; v0.1.0 permits one validated start attempt per process because Laravel Rust logging is process-global.
- A persisted `APP_KEY` / cross-launch encrypted application state (v0.1.0 generates a fresh key per instance; persistent encryption-dependent state is unsupported across launches, though ordinary unencrypted persistent storage may still work when configured through `database_env`).

---

## 3. API surface overview

| Type | Kind | Responsibility |
|------|------|----------------|
| `DesktopConfig` | struct | Configuration passed to `DesktopServer::new`. Requires the application's absolute Laravel base path (`app_base_path`), and accepts two reviewed environment allowlists: non-security metadata (`extra_env`: `APP_NAME`) and database connection settings (`database_env`: `DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`). |
| `DesktopServer` | struct | Entry point. Owns config; bootstraps the Laravel Rust application (including binding the loopback listener) and starts serving via `start()`. Only one validated start attempt is permitted per process. |
| `ServerHandle` | struct | Owning handle to a running server: the task `JoinHandle`, shutdown sender, and abort handle. Any `LogGuard` created by the package is owned by the server task; an already-installed subscriber remains externally owned. Self-consuming `shutdown()` provides bounded graceful shutdown; dropping the handle requests cancellation. Also the source of the dynamic `base_url`/`origin` after start. |
| `DesktopError` | enum | Startup, I/O, and runtime errors from `DesktopServer::start()` and the server task (`Io`, `Startup`, `Runtime`). Shutdown results are reported separately via `ShutdownError`. |
| `ShutdownError` | enum | Shutdown outcome: confirmed `Server(DesktopError)` or `Unconfirmed { error, server }` carrying the still-owned handle. |
| `wait_for_ready` | fn | Polls `GET /up` until ready or timeout. Free function for reuse and testing. |

**Not provided by this API:** WebView creation, `on_navigation`/`on_new_window` guards, Tauri config enforcement, CSP response headers, and authentication/CSRF middleware. These are application-owned; `docs/architecture.md` §9 defines the mandatory integration requirements and `docs/security.md` §5 documents the corresponding controls. The package API cannot enforce them, so using `DesktopServer` alone does not make the WebView or mutating routes secure.

---

## 4. Public types and methods — detailed specification

For each item: responsibility, why public, owner, lifecycle, error behavior.

### 4.1 `DesktopConfig`

```rust
pub struct DesktopConfig {
    /// Absolute path to the Laravel application root (contains public/, resources/, storage/).
    pub app_base_path: std::path::PathBuf,
    /// Application metadata; only allowlisted keys accepted (`APP_NAME`).
    pub extra_env: Vec<(String, String)>,
    /// Application-owned database connection settings; only the reviewed
    /// Laravel Rust database allowlist is accepted (`DB_CONNECTION`,
    /// `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`,
    /// `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`).
    pub database_env: Vec<(String, String)>,
}
```

- **Responsibility:** Holds application configuration supplied by the application. `app_base_path` is required and must be an absolute path to the prepared Laravel application root; the package validates that it is absolute and an existing directory, canonicalizes it, and sets `APP_BASE_PATH` to that canonical path before `try_create()`. The root must contain Laravel's runtime resources (`public/`, `resources/`, and `storage/`); the application must ensure `storage/` is writable. The implementation should reject a missing required runtime directory, but the application remains responsible for verifying write access in its packaged integration tests. The package does not copy or provision application resources. If a packaged app's resource directory is read-only, the application must prepare a suitable writable runtime tree (for example, under per-user application data) and pass that path. The package fixes everything security- and lifecycle-relevant: `APP_BASE_PATH` from `app_base_path`, `APP_ENV=production`, `APP_DEBUG=false`, `APP_URL` derived from the bound port, `127.0.0.1` only, in-memory cache/session/queue, `LOG_CHANNEL=stderr`, `LOG_LEVEL=warn`, and a fresh `APP_KEY` per instance. Inputs are separated into two explicit, reviewed v0.1.0 allowlists:
  - `extra_env` accepts only non-security metadata keys: **`APP_NAME` only** (the only non-fixed variable used by the POC).
  - `database_env` accepts only reviewed Laravel Rust 0.6.0 database connection keys: **`DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`**. This is the supported v0.1.0 mechanism for configuring the application's default database connection (for example a SQLite file URL or PostgreSQL/MySQL `DATABASE_URL`, provided the application enables the corresponding Laravel Rust database feature). Named/custom connections beyond Laravel Rust's env-configured default connection remain application/framework-owned and are not configured through this struct in v0.1.0. Database values may contain credentials: they are kept in memory, passed only into the isolated application environment, and must never be logged or echoed in errors (M12).
  Any key not on the relevant allowlist — including fixed package keys (`APP_BASE_PATH`, `APP_ENV`, `APP_DEBUG`, `APP_URL`, `APP_KEY`, `LOG_CHANNEL`, `LOG_LEVEL`, `CACHE_STORE`, `SESSION_DRIVER`, `QUEUE_CONNECTION`) — is rejected. Neither input can override fixed package configuration or other framework/lifecycle assumptions. Additional keys must be added explicitly to the appropriate allowlist in a future version after security/lifecycle review; callers cannot extend either allowlist.
- **Why public:** Callers must construct it to create a `DesktopServer`. It is the configuration seam.
- **Owner:** The application resolves/prepares the Laravel application root and constructs the config; `DesktopServer` consumes it at `start()`.
- **Lifecycle:** Created before `DesktopServer::new`; consumed (or cloned) by `start()`. No state after construction.
- **Error behavior:** None (infallible struct). Validation of `app_base_path` (absolute, existing directory, canonicalizable) and the `extra_env`/`database_env` allowlists happens inside `start()`; invalid input surfaces as `DesktopError::Startup` before Laravel boots. The implementation must not silently fall back to the process working directory.

> **Application root versus writable data directory:** `app_base_path` and the per-user application-data directory are separate concerns. `app_base_path` identifies the Laravel runtime tree; the database file and other user data belong under per-user application data. The runtime tree must provide `public/`, `resources/`, and writable `storage/` paths. Tauri's resource directory may be read-only after packaging, so the application must provision a writable runtime tree when necessary; this package does not copy assets or choose that location.
>
> **Persistent SQLite storage:** Laravel Rust resolves a relative SQLite path such as `sqlite://storage/app.sqlite?mode=rwc` relative to the Laravel application root (`APP_BASE_PATH`), not the process working directory. A relative URL is therefore not made incorrect merely because a desktop launcher changes the working directory. For persistent desktop data, the application should nevertheless resolve its platform-appropriate, per-user application-data directory, create it with appropriate permissions, and pass an **absolute** SQLite file URL through `database_env`. This is a deliberate data-location and persistence choice: it keeps user data outside a replaceable or read-only packaged runtime tree and gives the application a stable, explicit location. The package does not choose or create the application's data directory. There are two application-owned startup patterns:
>
> 1. **Resolve before Tauri setup (pre-start pattern):** use a platform path provider before calling `DesktopServer::start()`. This is the sequence shown in §5: resolve/create the directory, construct `database_env`, start the server, wait for readiness, then build/run Tauri and open the WebView.
> 2. **Resolve from Tauri setup:** when the application uses Tauri's `AppHandle::path()` resolver, create the Tauri application first. Inside its `setup` callback, resolve/prepare the Laravel runtime root and the per-user data directory separately, construct `DesktopConfig` with the absolute `app_base_path` and absolute SQLite URL, start the server using `tauri::async_runtime::block_on`, wait for readiness, and only then create the WebView. Retain the returned `ServerHandle` in application-owned state that outlives the setup callback; after the event loop exits, take that handle and shut it down. In this pattern the server does **not** start before Tauri setup.
>
> These are alternative application startup flows, not steps to combine. The exact absolute URL encoding must follow the SQLite URL syntax supported by the selected Laravel Rust version and be tested on each target OS. Persistent database bytes do not require a persistent `APP_KEY` unless the application stores encrypted/key-dependent values in them.

> **Key lifecycle (v0.1.0 limitation):** `APP_KEY` is generated fresh for every application instance and is never persisted. A freshly generated key cannot decrypt data encrypted under a previous instance's key, so **persistent encryption-dependent state is unsupported across launches** (persistent encrypted values, encrypted model attributes, or any key-dependent data are unusable across launches). Ordinary unencrypted persistent storage may still work when the application configures its database through `database_env` above. A persisted application key with explicit first-run generation and secure storage is deferred to a future version; it must be kept out of logs and ordinary configuration output.

> **Open question (deferred):** Should `DesktopConfig` expose `app_env`, `log_level`, or an `auth_required` flag? v0.1.0 keeps it minimal with only the reviewed allowlists (`extra_env`: `APP_NAME`; `database_env`: database connection settings); overrides of security-relevant values are deliberately not exposed. Extending the allowlists or adding explicit override fields is deferred to a future version with security review.

### 4.2 `DesktopServer`

```rust
pub struct DesktopServer { /* private fields */ }

impl DesktopServer {
    pub fn new(config: DesktopConfig) -> Self;
    pub async fn start(self) -> Result<ServerHandle, DesktopError>;
}
```

- **Responsibility:** The single entry point. `new` stores the config; `start` performs the full boot sequence:
  1. Validate `app_base_path` as an absolute existing directory, canonicalize it, require the Laravel runtime directories, and set `APP_BASE_PATH` to that value. Validate `extra_env` and `database_env` against their reviewed allowlists.
  2. Acquire the process-wide one-shot start gate. If another valid start has already acquired it, return `DesktopError::Startup` before binding, booting Laravel, or initializing logging. The gate is never released after acquisition, including after a later startup error or shutdown.
  3. Bind the ephemeral loopback listener `127.0.0.1:0` internally and derive `APP_URL`/`origin`; build isolated `Env` (allowlisted metadata/database values applied; fixed package values and `APP_BASE_PATH`/`APP_URL` take precedence).
  4. `ApplicationBuilder::try_create()` → `boot().await`.
  5. Call `init_logging()`. If it returns a `LogGuard`, move that guard into the server task. If it returns `AlreadyInstalled`, rely on the existing subscriber owner to retain its own guard for the process lifetime; do not claim the package owns that guard.
  6. `into_router()` → `axum::serve(listener, router).with_graceful_shutdown(...)` spawned on `tauri::async_runtime`.
  7. Move any package-created `LogGuard` into the server task; return a `ServerHandle` owning the task `JoinHandle`, shutdown sender, and abort handle. The dynamic `base_url`/`origin` are available via the returned handle.
- **Why public:** It is the package's primary entry point. Without it, callers cannot bootstrap a desktop server.
- **Owner:** The caller creates and owns it until `start()` consumes it.
- **Lifecycle:** `new` → `start(self)` → `ServerHandle`. `DesktopServer` is consumed by `start()` so boot cannot be half-applied. The process-wide start gate is acquired after configuration validation and before listener binding/application boot; it is never released, including after a later startup error or server shutdown; a second valid start attempt in the same process returns `DesktopError::Startup`. A fresh process is required to start another instance.
- **Error behavior:**
  - `DesktopError::Io` — listener binding and socket I/O failures (e.g. `bind()` on `127.0.0.1:0`, `AddrInUse`).
  - `DesktopError::Startup` — process-wide single-start gate already consumed, invalid `app_base_path`, environment validation, Laravel application construction/boot, and logging initialization failures (`try_create`, `boot`, `init_logging`); any resources acquired so far are cleaned up before returning.
  - `DesktopError::Runtime` — server-task and shutdown failures after the server has started (task panic, forced-cancellation timeout, drain timeout). These are runtime failures, not startup failures.
  - On startup failure, no `ServerHandle` is returned and nothing is left running (the `LogGuard` is dropped, no task is spawned).

> **Readiness (future design):** The current release has no `wait_for_ready` helper, no `ServerHandle::shutdown()` method, and no `ShutdownError`; `start()` does not wait for readiness, and dropping the handle only requests cancellation without confirming termination. In the future target design, readiness is a separate step (`wait_for_ready`) so callers (e.g. Tauri `setup`) can decide how long to wait and what to do on timeout. **If readiness times out, the server remains running** until the caller explicitly shuts it down or drops the handle. The caller should use `server.shutdown()` to obtain a bounded, observable graceful-shutdown result. Dropping the handle is a safety fallback: its `Drop` implementation requests task cancellation; it does not wait for termination or report whether cancellation completed. Any `LogGuard` created by the package is owned by the server task, so dropping the handle cannot prematurely drop that guard while the task is still executing. This keeps the entry point deterministic.

### 4.3 `ServerHandle`

> **Future shutdown API:** In the current release, `ServerHandle` exposes only `addr()`, `base_url()`, and `origin()`, and supports cancellation-on-drop. `shutdown()` and `ShutdownError` below are proposed future lifecycle design and are not implemented.

```rust
pub struct ServerHandle { /* private fields */ }

impl ServerHandle {
    pub fn addr(&self) -> std::net::SocketAddr;
    pub fn base_url(&self) -> &str;
    pub fn origin(&self) -> &url::Url;
    pub async fn shutdown(self) -> Result<(), ShutdownError>;
}
```

- **Responsibility:** Own the running server's control handles: the task `JoinHandle`, shutdown `oneshot::Sender`, and task `AbortHandle`. When `init_logging()` creates a `LogGuard`, the server task owns it and keeps it alive until the task actually exits; an `AlreadyInstalled` subscriber is externally owned. `shutdown()` stops accepting, drains in-flight requests (bounded graceful phase), then requests forced cancellation if needed.
- **Why public:** It is the only way to shut down cleanly and the only source of the bound `base_url`/`origin` after start. It must be public so Tauri `setup`/main can hold it across the event loop.
- **Owner:** Returned by `DesktopServer::start`; consumed by `shutdown(self)`. On unconfirmed termination, `shutdown()` returns the handle **still owned** (inside `ShutdownError::Unconfirmed`) so the caller cannot accidentally drop it.
- **Lifecycle:** `start()` → `shutdown(self)` for observable bounded shutdown. After confirmed termination (Ok or confirmed error), the task has exited and any package-created `LogGuard` is dropped. After an unconfirmed shutdown, the caller receives the still-owned handle and may retry. If that handle is dropped, `Drop` requests task cancellation; the task retains its own `LogGuard` until it actually exits.
- **Drop policy (safety fallback):** `ServerHandle` implements `Drop`. If a live handle is dropped without a confirmed `shutdown()`, it requests cancellation through the task's `AbortHandle`. `Drop` cannot await task termination, so it does not promise a bounded completion result. Any `LogGuard` created by the package is task-owned; it is not dropped merely because the public handle is dropped, and remains alive until the task future is actually destroyed. A task stuck in non-yielding work may not observe cancellation until it yields; process termination remains the only hard cutoff. Applications should still call `shutdown()` and inspect its result during normal exit. Because a type with `Drop` cannot move fields directly out of `self`, the implementation must store the join handle (and any other fields needed by `shutdown`) in `Option` or an equivalent internal ownership wrapper; `shutdown(mut self)` takes the fields, and restores the live task into the returned `Unconfirmed` handle when termination cannot be confirmed.

- **Error behavior:** `ShutdownError` (see §4.5):
  - `ShutdownError::Server(DesktopError)` — termination confirmed; server reported an error during graceful drain.
  - `ShutdownError::Unconfirmed { error, server }` — the graceful and forced wait deadlines expired; the task may still be running; `server` is the still-owned `ServerHandle` (boxed). Dropping this handle invokes the same cancellation fallback described below; it does not synchronously guarantee termination.

### 4.4 `wait_for_ready` (future design)

> **Future readiness API:** `wait_for_ready` is not implemented in the current release. `start()` returns without waiting for `/up`; callers currently need to probe readiness themselves.

```rust
pub async fn wait_for_ready(origin: &url::Url, timeout: std::time::Duration) -> std::io::Result<()>;
```

- **Responsibility:** Poll `GET <origin>/up` over raw TCP until HTTP 200 or the single overall `timeout` deadline expires. Used after `start()` and before opening the WebView. The implementation establishes one absolute deadline at entry; every connect, request write, response-header read, and retry delay is bounded by the remaining time to that deadline. It must not restart the timeout for each probe or I/O phase. Send `Connection: close`, read only through the complete HTTP response header, and cap the header size (for example, 16 KiB); the response body is not needed to establish readiness.
- **Why public:** Readiness is a cross-cutting concern; callers (Tauri `setup`, tests) need it without re-implementing the probe. It is a free function (no state) so it is easy to unit-test and mock.
- **Owner:** None (stateless). The caller supplies `origin` and `timeout`.
- **Lifecycle:** One-shot async operation; completes when ready or times out.
- **Error behavior:** `std::io::Error` with `ErrorKind::TimedOut` when the overall deadline expires (with detail about the last probe). `InvalidInput` if `origin` is not an exact HTTP loopback origin: scheme `http`, host IPv4 `127.0.0.1`, an explicit nonzero port, no credentials, no query, no fragment, and the root path (`/`) only. The `url::Url` parser canonicalizes an origin URL such as `http://127.0.0.1:12345` to a URL whose path is `/`, so this is the normal representation returned by `ServerHandle::origin()`; non-root paths are rejected. The implementation must include a readiness test using the exact URL returned by `ServerHandle::origin()`, plus tests where a peer accepts a connection but stalls before completing the response headers, sends an incomplete/malformed response, or never accepts a connection. Each failed probe (connection error, write error, malformed/incomplete response, non-200 status) is recorded as the last detail and retried only while time remains. A probe must never exceed the remaining overall deadline, including when TCP connects successfully but no complete response arrives. **On timeout the server remains running; the caller must explicitly call `ServerHandle::shutdown()` to clean up.**

### 4.5 Error types

```rust
pub enum DesktopError {
    Io(std::io::Error),
    Startup(String),
    Runtime(String),
}

pub enum ShutdownError {
    Server(DesktopError),
    Unconfirmed {
        error: DesktopError,
        server: Box<ServerHandle>,
    },
}
```

- **Responsibility:** Distinguish startup errors from shutdown errors, and confirmed termination from unconfirmed termination.
- **Why public:** Callers must match on `Unconfirmed` to decide whether to retain/retry the handle or allow its `Drop` fallback to request cancellation. The error keeps ownership explicit; the fallback prevents an ordinary drop from silently leaving a normally cancellable server task running.
- **Owner:** Returned by `DesktopServer::start` (`DesktopError`) and `ServerHandle::shutdown` (`ShutdownError`).
- **Lifecycle:** Value types; no resources beyond the boxed `ServerHandle` in `Unconfirmed`.
- **Error behavior:** `DesktopError` implements `std::error::Error` and `From<io::Error>`. `ShutdownError::source()` returns the inner `DesktopError`. `Unconfirmed` carries `Box<ServerHandle>` to make retention explicit.

---

## 5. Illustrative usage (future target design)

> **Future design examples:** The examples in this section use `wait_for_ready`, `ServerHandle::shutdown()`, and `ShutdownError`, which are **not available in the current release**. They illustrate the proposed future lifecycle contract. With the current crate, the only shutdown control is dropping `ServerHandle`, which requests task cancellation via `abort()` without awaiting or confirming termination; the task-owned `LogGuard` remains alive until the task actually exits.

The first example uses the **pre-start pattern**: resolve the Laravel runtime root and per-user data directory with a platform path provider, then start the backend before constructing the Tauri application. The resolver functions below are application-owned placeholders; they must return an absolute runtime-root path and an absolute SQLite file URL. The alternative **Tauri setup pattern** is described after the example and starts Tauri before resolving paths or starting the backend.

```rust
use laravel_rust_desktop::{DesktopConfig, DesktopServer, ServerHandle, ShutdownError, wait_for_ready};
use std::time::Duration;

async fn start_backend() -> Result<(laravel_rust_desktop::ServerHandle, url::Url), Box<dyn std::error::Error>> {
let app_base_path = resolve_and_prepare_writable_laravel_runtime_root()?;
let absolute_sqlite_url = resolve_and_create_app_data_sqlite_url()?;
let config = DesktopConfig {
    app_base_path,
    extra_env: Vec::new(),
    // Enable the matching Laravel Rust database feature (e.g. database-sqlite).
    database_env: vec![
        ("DB_CONNECTION".into(), "sqlite".into()),
        ("DATABASE_URL".into(), absolute_sqlite_url),
    ],
};

// 2. Bootstrap and start serving (runs on tauri::async_runtime).
// Binding the loopback listener is internal to `start()`.
let server = match DesktopServer::new(config).start().await {
    Ok(server) => server,
    Err(error) => return Err(error.into()), // nothing left running; resources cleaned up
};

// 3. Discover the dynamic endpoint.
let origin = server.origin().clone(); // owned URL: http://127.0.0.1:<port>

// 4. Wait for readiness before opening the WebView.
// On timeout the server remains running: call shutdown() for a bounded result.
// Dropping a live or Unconfirmed handle requests cancellation as a fallback.
if let Err(error) = wait_for_ready(&origin, Duration::from_secs(10)).await {
    // Readiness failed: shut down the server rather than dropping the handle.
    match server.shutdown().await {
        Ok(()) => {}
        Err(ShutdownError::Server(error)) => {
            // Termination is confirmed, but report the server failure.
            eprintln!("server shutdown reported: {error}");
        }
        Err(ShutdownError::Unconfirmed { server, .. }) => {
            // The task may still be running. Retry shutdown; if it is still
            // unconfirmed, dropping that returned handle requests cancellation.
            match server.shutdown().await {
                Ok(()) => {}
                Err(ShutdownError::Server(error)) => {
                    eprintln!("server shutdown reported: {error}");
                }
                Err(ShutdownError::Unconfirmed { server, .. }) => {
                    drop(server);
                    std::process::exit(1);
                }
            }
        }
    }
    return Err(error.into());
}

Ok((server, origin))
}

// Call from the synchronous Tauri startup path; Tauri owns this runtime.
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (server, origin) = tauri::async_runtime::block_on(start_backend())?;

    // Build the Tauri app with `origin`, then run its event loop here.
    // Keep `server` in scope until run_return() has returned.
    let _ = origin;
    // After the event loop exits, use the same bounded shutdown helper shown below.
    shutdown_backend(server);
    Ok(())
}

// Retain/retry an unconfirmed handle; never let `?` discard it implicitly.
fn shutdown_backend(server: ServerHandle) {
    match tauri::async_runtime::block_on(server.shutdown()) {
        Ok(()) => {}
        Err(ShutdownError::Server(error)) => {
            eprintln!("server shutdown reported: {error}");
        }
        Err(ShutdownError::Unconfirmed { error, server }) => {
            eprintln!("server shutdown was not confirmed; retrying: {error}");
            match tauri::async_runtime::block_on(server.shutdown()) {
                Ok(()) => {}
                Err(ShutdownError::Server(error)) => {
                    eprintln!("server shutdown reported after retry: {error}");
                }
                Err(ShutdownError::Unconfirmed { error, server }) => {
                    eprintln!("server termination remains unconfirmed: {error}");
                    // Drop requests cancellation; process exit is the hard cutoff.
                    drop(server);
                    std::process::exit(1);
                }
            }
        }
    }
}
```

The pre-start example resolves the data directory and `DesktopConfig` before Tauri is built, then starts the server on Tauri's runtime before the event loop. The `start_backend()` future is driven with `tauri::async_runtime::block_on`; it does not create a second runtime or require `#[tokio::main]`.

For the **Tauri setup pattern**, reverse that ordering: build the Tauri application first; in its `setup` callback, resolve/prepare the Laravel runtime root and the per-user application-data directory separately, build `DesktopConfig`, and call `tauri::async_runtime::block_on(DesktopServer::new(config).start())`. If `wait_for_ready(...)` fails, call `shutdown_backend(server)` before returning the setup error; do not let `?` implicitly drop the live handle. On success, store the `ServerHandle` in application-owned state (for example, an `Arc<Mutex<Option<ServerHandle>>>` shared with the code that runs after `run_return`). After the event loop exits, take the handle and call `shutdown_backend(server)`. Do not attempt to resolve an `AppHandle` path during pre-start configuration.

The following Tauri integration is an **illustrative application-owned sketch**, not a crate-provided helper. The imports, application error conversion, and event-loop details are omitted; the navigation predicate is shown below so its required behavior is explicit. The application must also set `withGlobalTauri: false` and avoid unnecessary capabilities/commands in `tauri.conf.json`. Omitting the navigation/popup guards or Tauri hardening leaves the WebView unprotected (`docs/architecture.md` §3.3 and §9).

Clone the origin before creating the setup closure. This gives the closure owned values and leaves `server` available for shutdown after the event loop exits:

```rust
let entry_url = origin.clone();
let navigation_origin = origin.clone();

tauri::Builder::default()
    .setup(move |app| {
        WebviewWindowBuilder::new(app, "main", WebviewUrl::External(entry_url.clone()))
            .on_navigation(move |url| is_allowed_navigation(&navigation_origin, url))
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .build()?;
        Ok(())
    })
    .build(tauri::generate_context!())?
    .run_return(|_handle, event| { /* ... */ });

// Application-owned predicate: allow navigation only to the backend's origin.
fn is_allowed_navigation(origin: &url::Url, candidate: &url::Url) -> bool {
    candidate.username().is_empty()
        && candidate.password().is_none()
        && candidate.origin() == origin.origin()
}
```

The credential checks are required because URL origins do not include userinfo. An origin-only comparison can therefore accept a URL such as `http://user:password@127.0.0.1:12345/`. Test the predicate against: the exact matching origin (allowed); a different port or host (denied); and a matching origin with a username, a password, or both (denied).

After the Tauri event loop exits, shut down the backend while retaining the handle until termination is confirmed:

```rust
match tauri::async_runtime::block_on(server.shutdown()) {
    Ok(()) => {}
    Err(ShutdownError::Server(e)) => {
        eprintln!("server shutdown reported: {e}");
    }
    Err(ShutdownError::Unconfirmed { server, .. }) => {
        match tauri::async_runtime::block_on(server.shutdown()) {
            Ok(()) => {}
            Err(ShutdownError::Server(e)) => {
                eprintln!("server shutdown reported: {e}");
            }
            Err(ShutdownError::Unconfirmed { server, .. }) => {
                // Dropping the handle requests cancellation. The task keeps
                // its LogGuard until it actually exits. A non-yielding task
                // cannot be synchronously stopped; process exit is the hard cutoff.
                drop(server);
                std::process::exit(1);
            }
        }
    }
}
```

---

## 6. Evaluation against design criteria

| Criterion | How the API addresses it |
|-----------|--------------------------|
| Ownership and lifetime | `ServerHandle` owns task/shutdown/abort control handles; a package-created `LogGuard` is task-owned, while an `AlreadyInstalled` subscriber is externally owned. `shutdown(self)` provides bounded confirmation; `Unconfirmed` returns the handle still owned. Dropping any live handle requests cancellation, while task-owned logging remains alive until task exit. |
| Laravel app construction + boot | `DesktopServer::start` validates/applies `APP_BASE_PATH`, acquires the process-wide start gate, then sequences listener binding → `try_create()` → `boot()` → `init_logging()` → `into_router()`; a package-created guard is task-owned. |
| Server startup + readiness | `start()` spawns `axum::serve` + graceful shutdown; `wait_for_ready()` polls `GET /up` separately so callers control the timeout. |
| Dynamic endpoint discovery | `ServerHandle::base_url()`/`origin()` expose the dynamically assigned `APP_URL` after `start()`. |
| Configuration | `DesktopConfig` is the only input; package requires and applies absolute `app_base_path` as `APP_BASE_PATH`, fixes `APP_ENV=production`, `APP_DEBUG=false`, loopback-only, fresh `APP_KEY`, isolated env, `LOG_CHANNEL=stderr`, `LOG_LEVEL=warn`, and in-memory cache/session/queue. `extra_env` is restricted to a reviewed v0.1.0 allowlist (`APP_NAME`); `database_env` is restricted to the reviewed database allowlist (`DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`). Any other key (including all fixed keys) is rejected with `DesktopError::Startup`. |
| Error handling | `DesktopError::{Io, Startup, Runtime}` covers start/server-task failures; `ShutdownError` distinguishes confirmed `Server` errors from `Unconfirmed` handling; `Unconfirmed` forces explicit retention/retry decision. |
| Shutdown semantics | Two bounded phases (graceful drain + forced cancellation); worst-case `2 × timeout`; unconfirmed termination returns owned handle. Dropping a live handle requests cancellation but cannot synchronously await it; process exit remains the hard cutoff for a non-yielding task. |
| Tauri integration | Runs on `tauri::async_runtime` (no second Tokio runtime); `block_on` for startup/shutdown, `spawn` for the server task; `app.run_return()` owns exit. The application owns WebView creation and must enforce navigation/popup guards and Tauri hardening; the crate API does not. |
| Async runtime compatibility | Compatible with Tauri's global multi-thread Tokio runtime; does not require `#[tokio::main]`. |
| Testability | Test absolute base-path resolution while the process working directory is unrelated; verify required runtime directories; test the process-wide single-start gate in a subprocess (second start rejected while active and after shutdown); verify task-owned `LogGuard` survives handle drop until task exit; and verify `AlreadyInstalled` leaves guard lifetime with the external installer. `wait_for_ready()` and `DesktopError` are independently testable. |

---

## 7. Open questions (recorded, not expanded)

1. **Should `DesktopServer::start` wait for readiness internally?** The proposal keeps them separate so callers control the timeout. Counter-argument: a combined `start_and_wait` reduces misuse. Deferred to implementation PR.
2. **Should `DesktopConfig` allow overriding `APP_ENV`/`APP_DEBUG`/`LOG_LEVEL` or adding more `extra_env`/`database_env` keys?** v0.1.0 fixes security/lifecycle values and restricts inputs to the reviewed allowlists (`APP_NAME`; the Laravel Rust database connection keys). A future version may add explicit, audited override fields or extend the allowlists after review.
3. **Default timeouts:** The POC uses `SHUTDOWN_TIMEOUT = 5s` (worst-case `10s`) and startup `10s`. Are these acceptable for all desktop platforms? Unverified on Windows/macOS.
4. **Multiple server instances per process:** v0.1.0 explicitly rejects a second `DesktopServer::start()` attempt in the same process, including after the first server has shut down. Laravel Rust logging installs a process-global subscriber, and its `LogGuard` lifetime cannot safely be modeled as one independent guard per concurrent server. Multiple independent desktop processes remain supported because each has its own subscriber and ephemeral port. Revisit only with a process-scoped logging owner and dedicated lifecycle tests.
5. **Authentication hook:** No auth primitive exists in v0.1.0. A future version needs a way for applications to register middleware/auth on mutating routes — outside this crate (application responsibility) or via a Laravel Rust API that does not yet exist.
6. **WebView integration helper:** Should a future version provide a Tauri integration helper that installs the exact-origin navigation guard and popup denial? v0.1.0 keeps WebView creation application-owned as a mandatory integration requirement (`docs/architecture.md` §9); the crate API cannot enforce it today.

---

## 8. Conventions followed

- Documentation-only: no `src/` changes, no `Cargo.toml` changes, no `poc/` changes.
- Signatures are illustrative; actual types/traits may differ in the implementation PR.
- Error types use `Box<ServerHandle>` in `Unconfirmed` to make retention explicit (mirrors the POC's proven `ShutdownError::Unconfirmed`).
- Async functions are designed to run on `tauri::async_runtime`, not a crate-owned Tokio runtime (single-runtime principle from `docs/architecture.md` §10).
