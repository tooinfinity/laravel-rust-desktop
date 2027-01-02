# Public API design: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Target design proposal — this document itself contains no production code. See “Implementation status” below for the subset currently implemented.

---

## 1. Purpose

This document proposes the **smallest reasonable public API** for `laravel-rust-desktop` v0.1.0. It is the Rust-side integration layer that lets a Tauri 2 desktop app boot a Laravel Rust application over loopback HTTP and serve it to a local WebView.

The API is deliberately minimal: one configuration type, one entry point, one server-handle type, one readiness helper, one blocking Tauri lifecycle facade, and error types (`DesktopError`, `ShutdownError`, `TauriStartError`). Every public item is justified by ownership, lifetime, and lifecycle concerns. This document describes the full **target v0.1.0 API**; see §1.1 for the currently implemented subset and the remaining deferred capabilities. Signatures are illustrative except where they describe the current implementation (§4.6 and §5).

### 1.1 Implementation status (current release)

The current crate implements the server core and the Tauri lifecycle facade:

- `DesktopConfig` validation and isolated environment construction.
- `DesktopServer::{new, with_routing, start}` with loopback binding (`127.0.0.1:0`), dynamic `APP_URL`, and Laravel Rust construction/boot/logging.
- `ServerHandle::{addr, base_url, origin}` for dynamic endpoint discovery and task ownership; `ServerHandle::shutdown()` for bounded graceful shutdown; `Drop` aborts the server task as a safety fallback but does not await or confirm termination.
- `wait_for_ready(origin, timeout)` for polling `GET /up` until the application is serving, distinct from listener binding.
- `TauriServer::{start, addr, base_url, origin, shutdown}` and `TauriStartError::{Start, Readiness}` as a blocking lifecycle facade for synchronous Tauri lifecycle locations. `TauriServer::start` starts the server, waits for readiness, and attempts bounded shutdown on readiness failure while preserving the cleanup result and any still-owned `Unconfirmed` handle. `TauriServer::shutdown` returns the core `ShutdownError` unchanged. `SHUTDOWN_TIMEOUT` is publicly re-exported.
- Typed startup/runtime errors (`DesktopError`, `ConfigError`, `RuntimeError`, `BootError`, `TauriStartError`) and `ShutdownError` for confirmed versus unconfirmed shutdown outcomes, as described in §§4.2–4.6.

The crate owns the server lifecycle and provides only the lifecycle facade. It does **not** create or manage the WebView; WebView navigation restrictions, popup denial, Tauri configuration hardening, CSP headers, and application authentication/CSRF remain mandatory **application integration requirements** (see `docs/architecture.md` §3.3 and §9; `docs/security.md` §5.4–§5.8).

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
- A WebView creation or WebView-hardening/Tauri integration helper. The lifecycle facade (§4.6) coordinates server startup and shutdown only. The application owns WebView creation and must configure navigation restrictions, popup denial, CSP, and Tauri hardening itself; the package cannot enforce them (`docs/architecture.md` §9).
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
| `TauriServer` | struct | Blocking Tauri lifecycle facade: starts the core server and awaits readiness on Tauri's global runtime, exposes endpoint accessors, and consumes itself in blocking shutdown that returns `ShutdownError` unchanged. |
| `TauriStartError` | enum | Startup outcome from `TauriServer::start`: `Start(DesktopError)` before a handle exists, or `Readiness { error, cleanup }` carrying the mandatory shutdown result, including any `Unconfirmed` handle. |

**Not provided by this API:** WebView creation, `on_navigation`/`on_new_window` guards, Tauri config enforcement, CSP response headers, and authentication/CSRF middleware. These are application-owned; `docs/architecture.md` §9 defines the mandatory integration requirements and `docs/security.md` §5 documents the corresponding controls. The package API cannot enforce them, so using `DesktopServer` or `TauriServer` alone does not make the WebView or mutating routes secure.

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
- **Error behavior:** None (infallible struct). Validation of `app_base_path` (absolute, existing directory, canonicalizable) and the `extra_env`/`database_env` allowlists happens inside `start()`; invalid input surfaces as `DesktopError::Config` before Laravel boots. The implementation must not silently fall back to the process working directory.

> **Application root versus writable data directory:** `app_base_path` and the per-user application-data directory are separate concerns. `app_base_path` identifies the Laravel runtime tree; the database file and other user data belong under per-user application data. The runtime tree must provide `public/`, `resources/`, and writable `storage/` paths. Tauri's resource directory may be read-only after packaging, so the application must provision a writable runtime tree when necessary; this package does not copy assets or choose that location.
>
> **Persistent SQLite storage:** Laravel Rust resolves a relative SQLite path such as `sqlite://storage/app.sqlite?mode=rwc` relative to the Laravel application root (`APP_BASE_PATH`), not the process working directory. A relative URL is therefore not made incorrect merely because a desktop launcher changes the working directory. For persistent desktop data, the application should nevertheless resolve its platform-appropriate, per-user application-data directory, create it with appropriate permissions, and pass an **absolute** SQLite file URL through `database_env`. This is a deliberate data-location and persistence choice: it keeps user data outside a replaceable or read-only packaged runtime tree and gives the application a stable, explicit location. The package does not choose or create the application's data directory. There are two application-owned startup patterns:
>
> 1. **Recommended — resolve before building Tauri (pre-start pattern):** use a platform path provider and `TauriServer::start` before creating the Tauri application. This is the sequence shown in §5.1: resolve/create the directory, construct `database_env`, start and await readiness, then build/run Tauri and open the WebView.
> 2. **Alternative — resolve from Tauri setup:** when the application uses Tauri's `AppHandle::path()` resolver, create the Tauri application first. Inside its `setup` callback, resolve/prepare the Laravel runtime root and the per-user data directory separately, finish fallible preparation, construct `DesktopConfig` with the absolute `app_base_path` and absolute SQLite URL, and start the server with `TauriServer::start` only then. Create the WebView after readiness; do not let configuration-declared windows load the Laravel origin because Tauri creates them before `setup` runs. Tauri panics when `setup` returns `Err`, so explicitly shut the server down on any later fallible setup failure. Retain the owning `TauriServer` in a caller-owned slot that outlives the setup callback; after `run_return` exits, take it and shut it down. In this pattern the server does **not** start before Tauri setup. See §5.2 for the validation limits of this pattern.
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
  2. Acquire the process-wide one-shot start gate. If another valid start has already acquired it, return `DesktopError::AlreadyStarted` before binding, booting Laravel, or initializing logging. The gate is never released after acquisition, including after a later startup error or shutdown.
  3. Bind the ephemeral loopback listener `127.0.0.1:0` internally and derive `APP_URL`/`origin`; build isolated `Env` (allowlisted metadata/database values applied; fixed package values and `APP_BASE_PATH`/`APP_URL` take precedence).
  4. `ApplicationBuilder::try_create()` → `boot().await`.
  5. Call `init_logging()`. If it returns a `LogGuard`, move that guard into the server task. If it returns `AlreadyInstalled`, rely on the existing subscriber owner to retain its own guard for the process lifetime; do not claim the package owns that guard.
  6. `into_router()` → `axum::serve(listener, router).with_graceful_shutdown(...)` spawned on `tauri::async_runtime`.
  7. Move any package-created `LogGuard` into the server task; return a `ServerHandle` owning the task `JoinHandle`, shutdown sender, and abort handle. The dynamic `base_url`/`origin` are available via the returned handle.
- **Why public:** It is the package's primary entry point. Without it, callers cannot bootstrap a desktop server.
- **Owner:** The caller creates and owns it until `start()` consumes it.
- **Lifecycle:** `new` → `start(self)` → `ServerHandle`. `DesktopServer` is consumed by `start()` so boot cannot be half-applied. The process-wide start gate is acquired after configuration validation and before listener binding/application boot; it is never released, including after a later startup error or server shutdown; a second valid start attempt in the same process returns `DesktopError::AlreadyStarted`. A fresh process is required to start another instance.
- **Error behavior:**
  - `DesktopError::Config(ConfigError)` — invalid `app_base_path`, missing/non-directory required runtime paths, or disallowed/duplicate keys in `extra_env`/`database_env`.
  - `DesktopError::AlreadyStarted` — the process-wide single-start gate was already consumed by a valid start attempt.
  - `DesktopError::Bind(io::Error)` — listener binding failures (e.g. `bind()` on `127.0.0.1:0`, `AddrInUse`).
  - `DesktopError::Construct(StartupError)` / `DesktopError::Boot(BootError)` / `DesktopError::Logging(LoggingError)` — failures from `try_create()`, `boot()`, or `init_logging()`; `AlreadyInstalled` is accepted as an external subscriber.
  - `DesktopError::Runtime(RuntimeError)` — listener adoption or runtime preparation failures during startup, and server-task/shutdown failures after the server has started (task panic, forced-cancellation timeout, drain timeout).
  - On startup failure, no `ServerHandle` is returned and nothing is left running (any `LogGuard` is dropped, no task is spawned).

> **Readiness and shutdown:** `DesktopServer::start()` does not wait for readiness. Readiness is a separate step (`wait_for_ready`), or `TauriServer::start` combines startup, readiness, and mandatory cleanup on readiness failure under the caller's timeout. **When using the core directly and readiness times out, the server remains running** until the caller explicitly shuts it down or drops the handle. The caller should use `ServerHandle::shutdown()` to obtain a bounded, observable graceful-shutdown result (`Ok`, `ShutdownError::Server`, or `ShutdownError::Unconfirmed` retaining the still-owned handle). Dropping the handle is a safety fallback: its `Drop` implementation requests task cancellation; it does not wait for termination or report whether cancellation completed. Any `LogGuard` created by the package is owned by the server task, so dropping the handle cannot prematurely drop that guard while the task is still executing. This keeps the entry point deterministic.

### 4.3 `ServerHandle`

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

### 4.4 `wait_for_ready`

```rust
pub async fn wait_for_ready(origin: &url::Url, timeout: std::time::Duration) -> std::io::Result<()>;
```

- **Responsibility:** Poll `GET <origin>/up` over raw TCP until HTTP 200 or the single overall `timeout` deadline expires. Used after `start()` and before opening the WebView. The implementation establishes one absolute deadline at entry; every connect, request write, response-header read, and retry delay is bounded by the remaining time to that deadline. It must not restart the timeout for each probe or I/O phase. Send `Connection: close`, read only through the complete HTTP response header, and cap the header size (for example, 16 KiB); the response body is not needed to establish readiness.
- **Why public:** Readiness is a cross-cutting concern; callers (Tauri `setup`, tests) need it without re-implementing the probe. It is a free function (no state) so it is easy to unit-test and mock.
- **Owner:** None (stateless). The caller supplies `origin` and `timeout`.
- **Lifecycle:** One-shot async operation; completes when ready or times out.
- **Error behavior:** `std::io::Error` with `ErrorKind::TimedOut` when the overall deadline expires (with detail about the last probe). `InvalidInput` if `origin` is not an exact HTTP loopback origin: scheme `http`, host IPv4 `127.0.0.1`, an explicit nonzero port, no credentials, no query, no fragment, and the root path (`/`) only. The `url::Url` parser canonicalizes an origin URL such as `http://127.0.0.1:12345` to a URL whose path is `/`, so this is the normal representation returned by `ServerHandle::origin()`; non-root paths are rejected. The implementation must include a readiness test using the exact URL returned by `ServerHandle::origin()`, plus tests where a peer accepts a connection but stalls before completing the response headers, sends an incomplete/malformed response, or never accepts a connection. Each failed probe (connection error, write error, malformed/incomplete response, non-200 status) is recorded as the last detail and retried only while time remains. A probe must never exceed the remaining overall deadline, including when TCP connects successfully but no complete response arrives. **On timeout the server remains running; the caller must explicitly call `ServerHandle::shutdown()` to clean up.**

### 4.5 Error types

Implemented in this release (`ConfigError`, `BootError`, and `RuntimeError` are also public and non-exhaustive where applicable; `DesktopError` and `TauriStartError` are `#[non_exhaustive]`):

```rust
#[non_exhaustive]
pub enum DesktopError {
    Config(ConfigError),
    AlreadyStarted,
    Bind(std::io::Error),
    Construct(laravel::foundation::StartupError),
    Boot(BootError),
    Logging(laravel::foundation::LoggingError),
    Runtime(RuntimeError),
}

pub enum ShutdownError {
    Server(DesktopError),
    Unconfirmed {
        error: DesktopError,
        server: Box<ServerHandle>,
    },
}
```

- **Responsibility:** Distinguish configuration, single-start gate, binding, construction, boot, logging, and runtime failures, and distinguish confirmed termination from unconfirmed shutdown. `TauriStartError` (§4.6) additionally distinguishes start failures from readiness failures with a mandatory cleanup result.
- **Why public:** Callers must match on `Unconfirmed` to decide whether to retain/retry the handle or allow its `Drop` fallback to request cancellation. The error keeps ownership explicit; the fallback prevents an ordinary drop from silently leaving a normally cancellable server task running.
- **Owner:** Returned by `DesktopServer::start` (`DesktopError`), `TauriServer::start` (`TauriStartError`), and `ServerHandle::shutdown` / `TauriServer::shutdown` (`ShutdownError`).
- **Lifecycle:** Value types; no resources beyond the boxed `ServerHandle` in `Unconfirmed`.
- **Error behavior:** `DesktopError`, `ConfigError`, `RuntimeError`, `BootError`, `ShutdownError`, and `TauriStartError` implement `std::error::Error` and preserve their underlying sources. `DesktopError` implements `From<ConfigError>`, `From<BootError>`, and `From<RuntimeError>`. `ShutdownError::source()` returns the inner `DesktopError`. `Unconfirmed` carries `Box<ServerHandle>` to make retention explicit, and `TauriStartError::Readiness` preserves the same `Result<(), ShutdownError>` in its `cleanup` field.

### 4.6 `TauriServer` and `TauriStartError`

Implemented in this release. `TauriServer` is a blocking lifecycle facade over the existing core; it does not replace `DesktopServer`, `ServerHandle`, or `wait_for_ready`.

```rust
#[must_use = "call TauriServer::shutdown() after the Tauri event loop exits"]
pub struct TauriServer { /* owns ServerHandle */ }

impl TauriServer {
    pub fn start(
        server: DesktopServer,
        readiness_timeout: std::time::Duration,
    ) -> Result<Self, TauriStartError>;

    pub fn addr(&self) -> std::net::SocketAddr;
    pub fn base_url(&self) -> &str;
    pub fn origin(&self) -> &url::Url;

    pub fn shutdown(self) -> Result<(), ShutdownError>;
}

#[non_exhaustive]
pub enum TauriStartError {
    Start(DesktopError),
    Readiness {
        error: std::io::Error,
        cleanup: Result<(), ShutdownError>,
    },
}
```

- **Responsibility:** Adapt server startup, readiness, endpoint discovery, and shutdown to synchronous Tauri lifecycle locations without creating a second runtime. `start` calls `DesktopServer::start()` through `tauri::async_runtime::block_on`, then waits with `block_on(wait_for_ready(origin, readiness_timeout))`. On readiness failure it calls `block_on(handle.shutdown())` before returning and stores that result in `TauriStartError::Readiness { error, cleanup }`. `shutdown(self)` calls `block_on(ServerHandle::shutdown(self))` and returns the core `ShutdownError` unchanged. `SHUTDOWN_TIMEOUT` (`5s` per phase) is publicly re-exported.
- **Ownership:** On a successful start, `TauriServer` exclusively owns the `ServerHandle`. `shutdown(self)` consumes the facade. A confirmed failure (`ShutdownError::Server`) confirms termination but still reports an error. An `Unconfirmed` result owns the still-live `Box<ServerHandle>` and must not be discarded. The helper performs no automatic retry.
- **Recommended integration:** Resolve paths and start the server **before** building Tauri (`main`), store only the immutable origin in Tauri managed state, run `app.run_return()`, then call `TauriServer::shutdown()` after it returns and apply an explicit exit-code policy. Pre-start avoids Tauri setup's panic-on-`Err` path and guarantees the server is ready before any window can load it.
- **Alternative integration (`setup`):** Supported only with these constraints: Tauri creates configuration-declared windows before invoking `setup`, so those windows must not load the Laravel origin; finish all fallible path/preparation work before starting; Tauri panics if `setup` returns `Err`, so any later fallible setup step must explicitly shut the server down on failure; store the owning `TauriServer` in a caller-owned slot (e.g. `Arc<Mutex<Option<TauriServer>>>`) and publish only immutable endpoint metadata to Tauri state; take/shut down after `run_return`. The setup path is validated with Tauri's mock runtime and on Linux/Xvfb; Windows/macOS real-event-loop validation remains pending.
- **Blocking-context contract:** `start` and `shutdown` are for synchronous `main`, Tauri `setup` reached through a synchronous `run_return`, or code after `run_return`. They panic if called from an active Tokio runtime context (for example inside an async task or a `#[tokio::main]` entry point), because `tauri::async_runtime::block_on` is called from within a runtime. Async callers must use the core async APIs directly. Methods are `#[track_caller]` so the panic attributes to the application call site.
- **Cleanup limits:** The facade attempts cleanup only when readiness fails inside `TauriServer::start`. After a successful start, cleanup happens only when the application calls `shutdown()` after `run_return()`. Tauri restart paths, `App::run`, abrupt process exit, signals, and panics do not return normally; `run_return()` is only an opportunity to run post-loop cleanup. Dropping a live `TauriServer` falls back to `ServerHandle`'s abort-only `Drop` and does not confirm termination.
- **Error ownership contract:** Both `TauriStartError::Readiness.cleanup` and `TauriServer::shutdown()` return `Result<(), ShutdownError>`. Handle all outcomes explicitly:

| Outcome | Required consumer behavior |
|----------|----------------------------|
| `Ok(())` | Shutdown confirmed. Report any primary readiness/exit error and exit nonzero where applicable. |
| `Err(ShutdownError::Server(error))` | Termination confirmed, but report the server error; do not report a clean exit. |
| `Err(ShutdownError::Unconfirmed { error, server })` | Preserve the returned `Box<ServerHandle>`; retry shutdown or retain it until deliberate nonzero process termination. Do not silently drop it or claim success. |

```rust
use laravel_rust_desktop::{ShutdownError, TauriStartError};

// Returns true only when shutdown was confirmed without a server error.
fn finish_shutdown(result: Result<(), ShutdownError>) -> bool {
    match result {
        Ok(()) => true,
        Err(ShutdownError::Server(error)) => {
            eprintln!("server shutdown reported an error: {error}");
            false
        }
        Err(ShutdownError::Unconfirmed { error, server }) => {
            eprintln!("server termination could not be confirmed: {error}");
            // Retry with block_on(server.shutdown()) from a synchronous
            // context, or retain the handle until deliberate nonzero exit.
            // Here the process will terminate immediately, so retain the
            // handle rather than dropping it while reporting failure.
            std::mem::forget(server);
            false
        }
    }
}

fn handle_start_failure(error: TauriStartError) -> ! {
    match error {
        TauriStartError::Start(error) => {
            eprintln!("desktop server startup failed: {error}");
        }
        TauriStartError::Readiness { error, cleanup } => {
            eprintln!("desktop server readiness failed: {error}");
            if !finish_shutdown(cleanup) {
                eprintln!("shutdown cleanup was not clean");
            }
        }
        _ => eprintln!("unknown desktop server startup failure"),
    }
    std::process::exit(1);
}
```

- **Why public:** It removes duplicated `block_on`/readiness/shutdown composition and preserves error ownership at the two Tauri lifecycle boundaries without introducing a plugin, event-loop runner, or WebView coupling.
- **Security boundary:** The facade improves lifecycle reliability around M10 only. It does **not** secure local loopback HTTP, authenticate callers, protect mutating routes, restrict WebView navigation, deny popups, configure Tauri IPC/CSP, or provide CSRF protection.

---

## 5. Illustrative usage

> **Implemented lifecycle contract:** `TauriServer`, `TauriStartError`, `wait_for_ready`, `ServerHandle::shutdown()`, and `ShutdownError` are available in this release. WebView creation, navigation/popup guards, and `tauri.conf.json` hardening remain application-owned and are not provided by the crate API; see `docs/architecture.md` §3.3 and §9 and `docs/security.md`. The examples below omit the application-owned SQLite URL resolution and Tauri context generation details.

### 5.1 Recommended: pre-start pattern

Resolve the Laravel runtime root and per-user data directory with a platform path provider, then start the backend before constructing the Tauri application. The resolver function is an application-owned placeholder; it must return an absolute runtime-root path. The absolute SQLite URL is optional and must follow the selected Laravel Rust SQLite URL syntax.

```rust
use std::time::Duration;
use laravel_rust_desktop::{
    DesktopConfig, DesktopServer, ShutdownError, TauriServer, TauriStartError,
};

fn main() {
    let app_base_path = resolve_and_prepare_writable_laravel_runtime_root();
    let config = DesktopConfig {
        app_base_path,
        extra_env: Vec::new(),
        database_env: Vec::new(), // Add reviewed DB_* keys for persistent storage.
    };

    let server = match TauriServer::start(DesktopServer::new(config), Duration::from_secs(10)) {
        Ok(server) => server,
        Err(error) => handle_start_failure(error),
    };

    // Publish only immutable endpoint metadata to Tauri state.
    let origin = server.origin().clone();

    // Build Tauri with `origin`, create the WebView there with exact-origin
    // navigation and popup guards, and run app.run_return(...) to completion.
    let exit_code = run_tauri_application(origin);

    // After run_return(), consume the server in this synchronous context.
    shutdown_and_exit(server, exit_code);
}

fn handle_start_failure(error: TauriStartError) -> ! {
    match error {
        TauriStartError::Start(error) => {
            // No server handle exists; nothing to shut down.
            eprintln!("desktop server startup failed: {error}");
        }
        TauriStartError::Readiness { error, cleanup } => {
            // The helper already attempted shutdown. Preserve and handle all
            // three cleanup outcomes, including any Unconfirmed handle.
            eprintln!("desktop server readiness failed: {error}");
            finish_cleanup(cleanup);
        }
        _ => eprintln!("unknown desktop server startup failure"),
    }
    std::process::exit(1);
}

fn finish_cleanup(result: Result<(), ShutdownError>) -> bool {
    match result {
        Ok(()) => true,
        Err(ShutdownError::Server(error)) => {
            eprintln!("server shutdown reported an error: {error}");
            false
        }
        Err(ShutdownError::Unconfirmed { error, server }) => {
            eprintln!("server termination could not be confirmed: {error}");
            // Retry with tauri::async_runtime::block_on(server.shutdown())
            // from this synchronous context, or retain the handle until
            // deliberate nonzero process termination.
            std::mem::forget(server);
            false
        }
    }
}

fn shutdown_and_exit(server: TauriServer, tauri_exit_code: i32) -> ! {
    let failure_code = if tauri_exit_code == 0 {
        1
    } else {
        tauri_exit_code
    };
    if finish_cleanup(server.shutdown()) {
        std::process::exit(tauri_exit_code);
    }
    std::process::exit(failure_code);
}
```

`TauriServer::start` and `TauriServer::shutdown` use Tauri's global runtime through `tauri::async_runtime::block_on`; they do not create a second runtime or require `#[tokio::main]`. They must not be called from an active async task (see §4.6). The application owns WebView creation and all mandatory security integration controls.

### 5.2 Alternative: Tauri setup pattern

Use this only when the application depends on Tauri's `AppHandle::path()` resolver. The setup closure must finish fallible preparation before starting the server, must not rely on configuration-declared windows loading the Laravel origin (Tauri creates them before `setup`), and must explicitly shut the server down if a later setup step fails because Tauri panics when `setup` returns `Err`. The snippet assumes the cleanup helpers from §5.1.

```rust
use std::sync::{Arc, Mutex};
use std::time::Duration;
use laravel_rust_desktop::{DesktopConfig, DesktopServer, TauriServer};

let slot: Arc<Mutex<Option<TauriServer>>> = Arc::new(Mutex::new(None));
let setup_slot = Arc::clone(&slot);

let app = tauri::Builder::default()
    .setup(move |app| {
        // Resolve/prepare paths using app.path() and finish all fallible work.
        let config = DesktopConfig {
            app_base_path: resolve_and_prepare_runtime_root(app)?,
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };

        let server = match TauriServer::start(DesktopServer::new(config), Duration::from_secs(10)) {
            Ok(server) => server,
            Err(error) => handle_start_failure(error),
        };
        let origin = server.origin().clone();
        app.manage(origin); // application-owned state wrapper omitted

        *setup_slot.lock().expect("server slot") = Some(server);

        // Create the WebView only after readiness, with required guards.
        if let Err(error) = create_guarded_webview(app, &origin) {
            eprintln!("could not create guarded WebView: {error}");
            let server = setup_slot
                .lock()
                .expect("server slot")
                .take()
                .expect("running server");
            // Explicitly shut down before returning/terminating. Do not let
            // Tauri panic on setup Err with a live server handle.
            shutdown_and_exit(server, 1);
        }
        Ok(())
    })
    .build(tauri::generate_context!())
    .expect("build Tauri application");

let exit_code = app.run_return(|_handle, _event| { /* ... */ });

let server = slot
    .lock()
    .expect("server slot")
    .take()
    .expect("setup stored the running server");
shutdown_and_exit(server, exit_code);
```

The setup pattern is validated with Tauri's mock runtime and on Linux/Xvfb; Windows and macOS real-event-loop smoke validation remains pending. Prefer pre-start when the application can resolve its data directory without `AppHandle::path()`.

### 5.3 Application-owned WebView controls (required, not provided)

The following Tauri integration is an **illustrative application-owned sketch**. The imports, application error conversion, and event-loop details are omitted; the navigation predicate is shown so its required behavior is explicit. The application must also set `withGlobalTauri: false` and avoid unnecessary capabilities/commands in `tauri.conf.json`. Omitting the navigation/popup guards or Tauri hardening leaves the WebView unprotected (`docs/architecture.md` §3.3 and §9).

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
    .run_return(|_handle, _event| { /* ... */ });

// Application-owned predicate: allow navigation only to the backend's origin.
fn is_allowed_navigation(origin: &url::Url, candidate: &url::Url) -> bool {
    candidate.username().is_empty()
        && candidate.password().is_none()
        && candidate.origin() == origin.origin()
}
```

The credential checks are required because URL origins do not include userinfo. An origin-only comparison can therefore accept a URL such as `http://user:password@127.0.0.1:12345/`. Test the predicate against: the exact matching origin (allowed); a different port or host (denied); and a matching origin with a username, a password, or both (denied).

---

## 6. Evaluation against design criteria

| Criterion | How the API addresses it |
|-----------|--------------------------|
| Ownership and lifetime | `ServerHandle` owns task/shutdown/abort control handles; a package-created `LogGuard` is task-owned, while an `AlreadyInstalled` subscriber is externally owned. `shutdown(self)` provides bounded confirmation; `Unconfirmed` returns the handle still owned. Dropping any live handle requests cancellation, while task-owned logging remains alive until task exit. |
| Laravel app construction + boot | `DesktopServer::start` validates/applies `APP_BASE_PATH`, acquires the process-wide start gate, then sequences listener binding → `try_create()` → `boot()` → `init_logging()` → `into_router()`; a package-created guard is task-owned. |
| Server startup + readiness | `start()` spawns `axum::serve` + graceful shutdown; `wait_for_ready()` polls `GET /up` separately so callers control the timeout. `TauriServer::start()` combines start + readiness for synchronous lifecycle locations and attempts shutdown if readiness fails, preserving the cleanup result. |
| Dynamic endpoint discovery | `ServerHandle::base_url()`/`origin()` expose the dynamically assigned `APP_URL` after `start()`. |
| Configuration | `DesktopConfig` is the only input; package requires and applies absolute `app_base_path` as `APP_BASE_PATH`, fixes `APP_ENV=production`, `APP_DEBUG=false`, loopback-only, fresh `APP_KEY`, isolated env, `LOG_CHANNEL=stderr`, `LOG_LEVEL=warn`, and in-memory cache/session/queue. `extra_env` is restricted to a reviewed v0.1.0 allowlist (`APP_NAME`); `database_env` is restricted to the reviewed database allowlist (`DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`). Any other key (including all fixed keys) is rejected with `DesktopError::Config`. |
| Error handling | `DesktopError` distinguishes configuration, start-gate, binding, construction, boot, logging, and runtime failures. `ShutdownError` distinguishes confirmed `Server` errors from `Unconfirmed` handling; `Unconfirmed` forces an explicit retention/retry decision. `TauriStartError` distinguishes pre-handle start failure from readiness failure and preserves the mandatory cleanup `Result<(), ShutdownError>` without discarding an `Unconfirmed` handle. |
| Shutdown semantics | Two bounded phases (graceful drain + forced cancellation); worst-case `2 × timeout`; unconfirmed termination returns owned handle. Dropping a live handle requests cancellation but cannot synchronously await it; process exit remains the hard cutoff for a non-yielding task. |
| Tauri integration | Runs on `tauri::async_runtime` (no second Tokio runtime); `block_on` for startup/shutdown, `spawn` for the server task; `app.run_return()` owns exit. `TauriServer` is the recommended pre-start lifecycle facade; the setup pattern is supported with documented ordering, panic-on-`Err`, and explicit cleanup constraints. The application owns WebView creation and must enforce navigation/popup guards and Tauri hardening; the crate API does not. |
| Async runtime compatibility | Compatible with Tauri's global multi-thread Tokio runtime; does not require `#[tokio::main]`. `TauriServer` blocking methods must not be called inside an active async runtime context; async callers use the core async APIs directly. |
| Testability | Test absolute base-path resolution while the process working directory is unrelated; verify required runtime directories; test the process-wide single-start gate in a subprocess (second start rejected while active and after shutdown); verify task-owned `LogGuard` survives handle drop until task exit; and verify `AlreadyInstalled` leaves guard lifetime with the external installer. `wait_for_ready()` and `DesktopError` are independently testable. The facade is covered by process-isolated success/readiness-failure tests, an async-context panic test, and a Tauri mock-runtime setup/post-`run_return` test. |

---

## 7. Open questions (recorded, not expanded)

1. **Should `DesktopServer::start` wait for readiness internally?** Resolved: no. `start()` binds and spawns the server without polling `/up`; readiness is a separate step through `wait_for_ready()`. For synchronous Tauri lifecycle locations, `TauriServer::start` combines both and attempts cleanup on readiness failure while still taking the readiness timeout from the caller.
2. **Should `DesktopConfig` allow overriding `APP_ENV`/`APP_DEBUG`/`LOG_LEVEL` or adding more `extra_env`/`database_env` keys?** v0.1.0 fixes security/lifecycle values and restricts inputs to the reviewed allowlists (`APP_NAME`; the Laravel Rust database connection keys). A future version may add explicit, audited override fields or extend the allowlists after review.
3. **Default timeouts:** `SHUTDOWN_TIMEOUT` is `5s` per phase (worst-case `10s` total), matching the POC and publicly re-exported for caller calculations. Startup/readiness timeout is caller-controlled through `wait_for_ready()` or `TauriServer::start()`. A failed readiness cleanup can therefore block for the readiness timeout plus up to `2 * SHUTDOWN_TIMEOUT`. Whether `5s` per phase is acceptable on all desktop platforms is unverified on Windows/macOS.
4. **Multiple server instances per process:** v0.1.0 explicitly rejects a second `DesktopServer::start()` attempt in the same process, including after the first server has shut down. Laravel Rust logging installs a process-global subscriber, and its `LogGuard` lifetime cannot safely be modeled as one independent guard per concurrent server. Multiple independent desktop processes remain supported because each has its own subscriber and ephemeral port. Revisit only with a process-scoped logging owner and dedicated lifecycle tests.
5. **Authentication hook:** No auth primitive exists in v0.1.0. A future version needs a way for applications to register middleware/auth on mutating routes — outside this crate (application responsibility) or via a Laravel Rust API that does not yet exist.
6. **WebView integration helper:** Should a future version provide a Tauri integration helper that installs the exact-origin navigation guard and popup denial? The server lifecycle facade (`TauriServer`) is provided, but v0.1.0 keeps WebView creation and hardening application-owned as mandatory integration requirements (`docs/architecture.md` §9); the crate API cannot enforce them today.

---

## 8. Conventions followed

- This document records the public API contract; §1.1 identifies the implemented subset, while earlier illustrative signatures in §§4.2–4.5 are retained for design rationale. §4.6 and §5 describe the implemented lifecycle facade and its exact signatures.
- Error types use `Box<ServerHandle>` in `Unconfirmed` to make retention explicit (mirrors the POC's proven `ShutdownError::Unconfirmed`). `TauriStartError::Readiness` preserves the same result without introducing another ownership abstraction.
- Async functions and the blocking facade run on `tauri::async_runtime`, not a crate-owned Tokio runtime (single-runtime principle from `docs/architecture.md` §10).
- The blocking facade is restricted to synchronous lifecycle contexts and fails with Tokio's runtime-in-runtime panic if called from an active async context.
