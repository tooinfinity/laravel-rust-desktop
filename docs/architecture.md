# Architecture: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Architecture specification for the current implementation. This document contains no production code; the crate implements the server-core subset of this architecture (see §2 and `src/lib.rs`). Tauri/WebView integration remains application-owned and is not implemented by the package.

---

## 1. Purpose and scope

This document defines the initial production architecture for `laravel-rust-desktop` v0.1.0, the Rust-side Tauri 2 integration layer for Laravel Rust desktop applications.

It establishes a technically justified design baseline for the crate. The crate currently implements the server-core public API (see `src/lib.rs` and `docs/api-design.md` §1.1), including the observable server lifecycle, graceful shutdown, and readiness polling; the remaining deferred capabilities are listed in §3.2 and §13. `docs/api-design.md` specifies the API and `docs/security.md` defines the security model.

### 1.1 What this document does

- Defines package responsibilities and boundaries.
- Describes the relationship between Laravel Rust, Tauri 2, and the WebView.
- Documents the application construction and boot sequence, dynamic loopback port allocation, `APP_URL`, server startup/readiness, application-owned WebView integration requirements, server task ownership, graceful shutdown, configuration, and component boundaries.
- Lists supported and deferred capabilities.
- Includes a Mermaid lifecycle diagram.

### 1.2 What this document does not do

- It does **not** implement the production API or modify Rust application code.
- It does **not** claim full lifecycle parity with Laravel Rust's native `serve` command. That parity is **not achievable** with Laravel Rust 0.6.0 public APIs (see §11.3).
- It does **not** cover mobile, packaging/updater, notifications, tray, end-to-end SQLite migration/persistence workflows, or non-loopback binding. Those are deferred. Database connection configuration is supported in v0.1.0 through the reviewed `database_env` allowlist (§5, §12); database pool shutdown remains unavailable with Laravel Rust 0.6.0 public APIs (§11.3).

---

## 2. Evidence base: POC proves, architecture proposes, unverified

The feasibility POC at `poc/` (`laravel-rust-tauri-poc`, v0.0.0, `publish = false`) depends on `laravel-rust = "=0.6.0"` and `tauri = "=2.13.1"`. All 8 POC tests pass and a headless WebView smoke test is available. The POC's `ServerHandle` owns `LogGuard` and has no cancellation-on-drop implementation; its unconfirmed-handle retention behavior must not be presented as proof of the proposed production ownership model.

| Area | What the POC proves | What this architecture proposes | What remains unverified |
|------|---------------------|---------------------------------|-------------------------|
| Loopback bind | `BoundLoopback::bind()` binds `127.0.0.1:0`, rejects non-loopback and address conflicts; port reserved before boot. | Same mechanism, bound internally by `DesktopServer::start` (not caller-facing). | None — proven. |
| App construction + boot | `try_create()` → `boot()` → `into_router()` works; `APP_URL` set from dynamic port. | Same sequence, plus explicit `APP_BASE_PATH` and logging initialization. | Packaged runtime-root resolution and validation; `init_logging()` ownership under an existing process-global subscriber. |
| HTTP serving | `axum::serve` + `with_graceful_shutdown` serves the router on Tauri's runtime; in-flight requests drain. | Same (Approach A). | Connection limits, idle timeout, body timeout — unavailable from public APIs. |
| Readiness | `GET /up` polling detects readiness and timeouts. | Same. | Readiness under cold boot on slow hardware (Windows WebView2, macOS WKWebView). |
| WebView startup | Tauri window loads `http://127.0.0.1:<port>` via `WebviewUrl::External`; navigation restricted to exact origin; popups denied. | **Application-owned** integration, not package API: exact-origin `on_navigation` guard, `on_new_window` deny, and Tauri hardening (§3.3, §9). | Cross-platform WebView behavior (WebKitGTK verified; WebView2/WKWebView not tested). |
| IPC | `__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows")` denied; `withGlobalTauri: false`, no capabilities. | **Application-owned** Tauri config (`withGlobalTauri: false`, empty capabilities, allowlisted commands). | Narrow command allowlist design for privileged local APIs. |
| Shutdown | Two-phase shutdown (graceful drain + forced cancellation) with unconfirmed-handle retention. POC `ServerHandle` owns `LogGuard`; dropping an unconfirmed handle detaches the task and drops that guard. | Implemented task-owned `LogGuard` plus `Drop` cancellation fallback; this differs from the POC. | Task-owned guard retention, cancellation-on-drop, and shutdown outcomes are covered by package lifecycle tests; forced cutoff below framework level and DB/tick/background shutdown coordination remain unavailable. |
| Auth / CSRF | None implemented; routes unauthenticated. | Application-level auth on mutating routes (requirement, not implementation). | Any concrete authentication mechanism. |

**Bottom line:** The POC demonstrates smoke-level HTTP serve/shutdown and WebView integration only. The production architecture adopts the POC's proven HTTP mechanism (Approach A: `into_router()` + `axum::serve`). The `APP_BASE_PATH` handling, process-wide single-start gate, task-owned `LogGuard`, observable shutdown, and cancellation-on-drop behavior are design decisions, not POC-proven behavior; the current crate implements the server-core subset and covers it with package tests. Lifecycle gaps that Laravel Rust 0.6.0 public APIs cannot close remain explicit.

---

## 3. Package responsibilities and boundaries

`laravel-rust-desktop` is the **integration layer** between a Laravel Rust application and a Tauri 2 desktop shell. It owns the Rust-side HTTP server lifecycle; it does not own the Laravel application business logic, WebView creation, Tauri configuration, the Tauri frontend, or the WebView rendering engine. The application owns those pieces and must satisfy the mandatory integration requirements in §3.3 and §9.

### 3.1 In scope for v0.1.0

| Responsibility | Owner | Notes |
|----------------|-------|-------|
| Bind ephemeral loopback port `127.0.0.1:0` before Laravel configures | `laravel-rust-desktop` | Reserves the port; derives `APP_URL`/`origin`. |
| Set Laravel application base path | `laravel-rust-desktop` from application-supplied `DesktopConfig::app_base_path` | Validates/canonicalizes the absolute runtime-root path and sets `APP_BASE_PATH` before `try_create()`. |
| Construct and boot the Laravel Rust application | `laravel-rust-desktop` calls `laravel-rust` | `try_create()` → `boot()` → `init_logging()` → `into_router()`. |
| Serve the Axum router on Tauri's Tokio runtime | `laravel-rust-desktop` | Approach A: `axum::serve` + `with_graceful_shutdown`; no second runtime. |
| Readiness detection via `GET /up` | `laravel-rust-desktop` | Polls loopback until 200 or timeout. |
| Own the server task and keep `LogGuard` alive for its lifetime | `laravel-rust-desktop` | Implemented task ownership; `ServerHandle` owns the join handle and shutdown sender, and cancellation is requested through `JoinHandle::abort`. Explicit `shutdown()` confirms termination; dropping a live handle requests cancellation. This ownership differs from the POC and is covered by package tests. |
| Graceful shutdown trigger and cleanup | `laravel-rust-desktop` (called by application on Tauri exit) | Application calls `block_on(server.shutdown())` after `app.run_return()` returns; package performs bounded shutdown. |
| Validate and apply allowlisted application configuration | `laravel-rust-desktop` | Requires absolute `app_base_path` and sets `APP_BASE_PATH`; rejects non-allowlisted keys; supports reviewed database settings through `database_env`. |
| Error types for startup and shutdown | `laravel-rust-desktop` | `DesktopError::{Io, Startup, Runtime}`, `ShutdownError::{Server, Unconfirmed}`, unconfirmed-handle retention. |

### 3.2 Out of scope for v0.1.0 (deferred)

| Capability | Reason | Revisit trigger |
|------------|--------|-----------------|
| Connection limits (`max_connections`) | `LimitedListener` is `pub(super)`; not public in Laravel Rust 0.6.0. | Public server-lifecycle API in Laravel Rust. |
| Idle timeout / request-body timeout / `408` | `header_read_timeout` and `TimedBody` are private inside `connections::serve`. | Public server-lifecycle API in Laravel Rust. |
| Forced shutdown timeout / cutoff | `shutdown_timeout`, `cut_off()`, `Shutdown` are `pub(crate)`. | Public server-lifecycle API in Laravel Rust. |
| Background-task / tick / DB shutdown coordination | `Shutdown::background()`, `Ticking::finish()`, `close_database()` are private; `host()` stays `None`. | Public server-lifecycle API in Laravel Rust. |
| Mobile, packaging, updater, tray, notifications | Tauri desktop focus; not part of the POC scope. | Separate feature PRs. |
| Unix-domain socket binding | Laravel Rust 0.6.0 `Server.host` is TCP only. | Framework support for non-TCP hosts. |
| Concrete authentication mechanism | No public Laravel Rust API authenticates local callers to the loopback server. | Application-level auth or framework auth API. |
| WebView creation / Tauri integration API | The package owns server lifecycle only; the application creates the WebView and must install navigation/popup guards and Tauri config (§3.3, §9). | A safe helper API designed post-v0.1.0. |
| End-to-end SQLite migration/persistence tooling and packaging | Database connection settings are supported through `database_env`, but SQLite migrations, long-term persistence validation, and bundling are application/framework concerns not covered by the POC. | Dedicated persistence/packaging work. |

### 3.3 Mandatory application integration requirements (not enforced by the package API)

The package's public API (`DesktopConfig`, `DesktopServer`, `ServerHandle`, `wait_for_ready`, errors) covers the Rust-side HTTP server lifecycle only. It does **not** create or control a WebView and does **not** configure the application's Tauri config or Laravel routes. The following are therefore **application-owned mandatory integration requirements**; using `DesktopServer` without them leaves the server or WebView unprotected, and the package cannot detect or enforce compliance:

| Requirement | Application owner | Reference |
|-------------|-------------------|-----------|
| Create the Tauri WebView on the exact `ServerHandle::origin()` and install an `on_navigation` guard that allows only that exact origin | Tauri integration code (`setup`) | §9; `docs/api-design.md` §5 |
| Deny new windows/popups via `on_new_window` returning `NewWindowResponse::Deny` | Tauri integration code | §9 |
| Harden Tauri IPC: `withGlobalTauri: false`, empty/minimal capabilities, allowlisted commands only | Application `tauri.conf.json` / Tauri builder | §9; `docs/security.md` §5.6 |
| Set CSP and security headers (`default-src 'self'`, `cache-control: no-store`, etc.) on served pages | Application routes (e.g. index handler) | §9; `docs/security.md` §5.9 |
| Application-level authentication on mutating routes; CSRF tokens for cookie/session-authenticated mutations | Application routes/middleware | `docs/security.md` §5.7–§5.8 |
| Host validation (`TrustHosts`) rejecting forged `Host` headers | Laravel Rust application configuration | `docs/security.md` §4.4 (M8) |

---

## 4. Relationship between Laravel Rust, Tauri 2, and the WebView

```
┌─────────────────────────────────────────────────────────────┐
│                    Desktop Process                          │
│  ┌──────────────┐  ┌───────────────────────────────────┐   │
│  │  Tauri 2     │  │  WebView (WebKitGTK / WebView2 /   │   │
│  │  runtime     │  │  WKWebView) — renders HTML/JS     │   │
│  │  (event loop │  │  loads http://127.0.0.1:<port>    │   │
│  │  + Tokio)    │  │  origin guard: application-owned  │   │
│  └──────┬───────┘  └───────────────────────────────────┘   │
│         │                                                    │
│         │ IPC (allowlisted commands only)                    │
│         ▼                                                    │
│  ┌───────────────────────────────────────────────────┐      │
│  │  laravel-rust-desktop (this crate)                │      │
│  │  ┌─────────────┐  ┌─────────────────────────────┐ │      │
│  │  │ ServerHandle│  │  BoundLoopback (127.0.0.1:0)│ │      │
│  │  │ - task      │  │  - reserves port, derives   │ │      │
│  │  │ - task/log  │  │    APP_BASE_PATH + APP_URL   │ │      │
│  │  └──────┬──────┘  └─────────────────────────────┘ │      │
│  │         │                                         │      │
│  │         │ serves Axum router                      │      │
│  │         ▼                                         │      │
│  │  ┌─────────────────────────────────────────────┐ │      │
│  │  │ Laravel Rust application (laravel-rust 0.6) │ │      │
│  │  │  try_create() → boot() → init_logging()     │ │      │
│  │  │  → into_router() (Axum Router)              │ │      │
│  │  └─────────────────────────────────────────────┘ │      │
│  └───────────────────────────────────────────────────┘      │
│                                                             │
│  Loopback TCP only (127.0.0.1). No TLS, no remote binding. │
└─────────────────────────────────────────────────────────────┘
```

- **Laravel Rust** provides the application backend: routing, kernel, request lifecycle, health endpoint (`/up`), encrypter, logging (`LogGuard`). It is invoked through public APIs only (`try_create`, `boot`, `init_logging`, `into_router`). It does **not** own the listener or the shutdown signal in this design — the package does.
- **Tauri 2** provides the desktop runtime (global multi-thread Tokio), the event loop (`app.run_return()`), the WebView window, and IPC. Tauri owns the runtime; the package's server task is spawned on `tauri::async_runtime`. The **application** creates the WebView using Tauri APIs; the package does not.
- **The WebView** is created by the application on the local Laravel origin (`WebviewUrl::External`). The application must install the exact-origin navigation guard and popup denial; the package API cannot enforce them (§3.3, §9). The WebView is a renderer, not a security boundary for the HTTP API (see `docs/security.md`).

---

## 5. Application construction and boot sequence

Once the application has prepared its paths and `DesktopConfig`, the backend sequence is the same in both patterns: validate configuration, bind the loopback listener, construct and boot Laravel Rust with explicit `APP_BASE_PATH`, initialize logging, build the router, spawn the server, and wait for readiness before loading the WebView. The ordering relative to Tauri is deliberately different:

- **Pre-start pattern (§5.1):** resolve the runtime root and per-user data directory, start the backend, wait for readiness, then build/run Tauri and create the WebView.
- **Tauri setup pattern (§5.2):** build the Tauri application first; inside `setup`, resolve the runtime root and per-user data directory, start the backend, wait for readiness, and only then create the WebView.

These are alternatives. Do not combine them or try to use `AppHandle::path()` before Tauri setup.

### 5.1 Pre-start path resolution (default documented sequence)

Use this pattern when the application can resolve its platform-appropriate per-user application-data directory before creating the Tauri application (for example, through a platform path provider):

1. **Resolve the Laravel runtime root (application-owned).** Resolve or prepare an absolute application root containing `public/`, `resources/`, and `storage/`; ensure `storage/` is writable. A packaged Tauri resource directory may be read-only, so the application must provision a writable runtime tree when necessary. Pass this path as `DesktopConfig::app_base_path`; the package does not copy or provision assets.
2. **Resolve persistent storage (application-owned).** Laravel Rust resolves relative SQLite paths against the Laravel application root (`APP_BASE_PATH`), not the process working directory. A changed working directory therefore does not by itself redirect a relative SQLite URL. For persistent desktop data, resolve and create a stable per-user application-data directory with appropriate permissions; if using SQLite, construct an absolute SQLite file URL under that directory and place it in `DesktopConfig::database_env`. This is a deliberate data-location choice that keeps user data outside a replaceable or read-only packaged runtime tree, rather than a workaround for working-directory changes.
3. **Construct configuration.** Create `DesktopConfig` with `app_base_path`, application metadata, and the resolved database URL. The package validates `app_base_path`, `extra_env` (`APP_NAME` only), and `database_env` (`DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`) against their reviewed constraints. Any invalid path or key returns `DesktopError::Startup` before Laravel boots.
4. **Start and boot the backend.** Call `DesktopServer::new(config).start()`. After validating/canonicalizing `app_base_path` and the environment allowlists, the package acquires the process-wide one-shot start gate; a second valid start is rejected before listener binding or Laravel boot. It then binds `127.0.0.1:0`, derives `APP_URL`/origin, sets `APP_BASE_PATH` to that absolute path, and builds an isolated `Env` (no ambient `.env`/host variables) with `APP_ENV=production`, `APP_DEBUG=false`, a freshly generated `APP_KEY`, in-memory cache/session/queue, `LOG_CHANNEL=stderr`, and the allowlisted settings. It then calls `ApplicationBuilder::try_create()` and `application.boot().await`. Fixed package values, `APP_BASE_PATH`, and `APP_URL` cannot be overridden. Database settings may contain credentials and must never be logged (M12).
5. **Initialize logging.** The package calls `application.init_logging()`. If it returns a `LogGuard`, that guard is moved into the server task. If `AlreadyInstalled` is returned, the application/component that installed the existing process-global subscriber must retain its own guard for the process lifetime; the package cannot own that guard.
6. **Build and serve the router.** `application.into_router()` produces the `axum::Router` (including kernel layers: tracing, `RequestId`, health fast-path, body-limit disabling). The listener is adapted to `tokio::net::TcpListener`; move any package-created `LogGuard` into the future that runs `axum::serve(listener, router).with_graceful_shutdown(shutdown_rx)` on `tauri::async_runtime`. The task owns the guard for its full lifetime. `ServerHandle` owns the task `JoinHandle`, shutdown sender, and abort handle.
7. **Wait for readiness.** Poll `GET <origin>/up` over raw TCP until status 200 or timeout. On timeout the server remains running; the caller must explicitly shut it down and retain any `ShutdownError::Unconfirmed` handle.
8. **Create Tauri and the WebView.** Build/run the Tauri application. In Tauri `setup`, create a WebView window with `WebviewUrl::External(origin)`, restrict `on_navigation` to the exact origin, and deny new windows. These are application-owned mandatory controls (§3.3, §9).

### 5.2 Tauri setup path resolution (when using `AppHandle::path()`)

Some applications choose to resolve the application-data directory through Tauri's `AppHandle::path()` API. Since an `AppHandle` is only available after Tauri setup begins, those applications **must not** follow the pre-start ordering above. Their sequence is:

1. Build the Tauri application first, with a setup callback that owns the startup operation.
2. Inside `setup`, use the supplied `AppHandle` path resolver to obtain/prepare the Laravel runtime root and the per-user application-data directory separately; ensure the runtime root contains `public/`, `resources/`, and writable `storage/`, creating a writable runtime tree if the packaged resource directory is read-only.
3. Construct `DesktopConfig` with the absolute runtime-root path in `app_base_path`. For SQLite, supply a separate absolute file URL under the per-user application-data directory through `database_env`. Validate the URL syntax against the selected Laravel Rust SQLite parser on every supported OS.
4. Use `tauri::async_runtime::block_on` inside setup to call `DesktopServer::new(config).start()`, then `block_on(wait_for_ready(server.origin(), timeout))`. If readiness fails, explicitly shut down the server; do not drop the handle or discard an `Unconfirmed` result.
5. Only after readiness succeeds, create the WebView with the exact server origin and mandatory navigation/popup guards.
6. Retain the `ServerHandle` in application-owned state that outlives the setup callback (for example, state shared with the code after `run_return`). When the Tauri event loop exits, take the handle and perform the bounded shutdown sequence in §10–§11.

These are **alternative application startup flows**: use pre-start resolution when the application can obtain its data directory before Tauri setup; use setup-time resolution when it depends on `AppHandle::path()`. Do not mix the orderings. In both cases the application—not the package—chooses the database location, creates the directory, and owns migrations/backups. The package does not create, migrate, back up, or choose the location of the database file.

The POC proves the server lifecycle using pre-start setup and demonstrates the WebView controls application-side. It does not prove the Tauri `AppHandle::path()` startup variant; that variant is an integration pattern to validate in the implementation and platform test matrix. POC tests prove that its handle retains `LogGuard` while the handle is retained; they do not prove task-owned guard retention after handle drop or cancellation-on-drop. Those proposed behaviors require dedicated production tests. An externally installed subscriber remains the responsibility of its installer.

---

## 6. Dynamic loopback port allocation

- The package binds `127.0.0.1:0` (ephemeral port) before any Laravel configuration.
- The OS assigns a free port; the package reads `local_addr()` and builds `APP_URL`/`origin` from it.
- Binding first reserves the port, preventing conflicts during boot.
- Non-loopback addresses are rejected (`InvalidInput`). Address-in-use conflicts surface as `AddrInUse`.
- The port is **dynamic per process instance**; there is no fixed port, no reserved port, and no reusable credentials.
- Consequence: consumers must discover the URL at runtime from the server handle (`base_url()` / `origin()`), not from a constant.

---

## 7. `APP_URL` configuration

- `APP_BASE_PATH` is set to the canonical absolute `DesktopConfig::app_base_path` **before** `try_create()`. This path must identify a prepared Laravel runtime root containing `public/`, `resources/`, and writable `storage/`; the package must not fall back to `.` or the process working directory.
- `APP_URL` is set to the bound loopback base URL (`http://127.0.0.1:<port>`) **before** `try_create()`, so Laravel's URL generation, redirect logic, and health-check origin all use the dynamic port.
- The environment is isolated from ambient variables and `.env` files to prevent accidental changes to the security posture (the POC does this via `Env::from_iter` + `replace_env`). `APP_BASE_PATH` is a fixed package value derived from the required absolute `app_base_path`; it cannot be overridden. `extra_env` is allowlist-only (`APP_NAME`); `database_env` is allowlist-only (reviewed Laravel Rust database connection keys). Any other key is rejected, so neither input can override fixed security/lifecycle configuration. Database settings are applied to the isolated environment before `try_create()`; database credentials are secrets and must never be logged (M12).
- `APP_ENV=production`, `APP_DEBUG=false` are fixed by the package for v0.1.0; overrides are deferred to a future version.

---

## 8. HTTP server startup and readiness detection

- **Transport:** Approach A — `axum::serve` (HTTP/1) over the independently bound listener, with `with_graceful_shutdown` on a Tauri-owned `oneshot`. This is the POC's proven approach. Approach B (raw `http1::Builder::serve_connection`) was evaluated and rejected: it adds complexity without closing any capability gap.
- **Readiness:** `wait_for_ready(origin, timeout)` polls `GET /up` over raw TCP until HTTP 200 or one overall deadline expires. Laravel Rust's health route (`/up`) is compiled into the router and has a kernel fast-path. The implementation must use one absolute deadline for the entire operation; every TCP connect, request write, response-header read, and retry delay is bounded by the remaining time. It sends `Connection: close`, reads through the complete response header only (the body is not needed), and caps header size (for example, 16 KiB). Connection failures, malformed/incomplete responses, and non-200 statuses are failed probes that may be retried while time remains. A peer that accepts TCP but stalls before completing the response must not extend the overall deadline.
- **Timeout:** bounded by that single overall deadline, not a fresh timeout per probe or I/O phase; on timeout the caller retains the `ServerHandle` and may retry or shut down. The POC uses 10s startup timeout.
- **What readiness does not prove:** full framework lifecycle (ticks, DB, background work) — those are unavailable in the independent approach (see §11).

---

## 9. Application integration: WebView creation and mandatory controls (not enforced by package)

The package does **not** create or manage the WebView, and its public API cannot install Tauri navigation/popup guards or modify the application's Tauri config. After readiness (`wait_for_ready`), the application **MUST** perform the following in its own Tauri integration. Omitting any item leaves the WebView unprotected; the package cannot detect or enforce compliance (§3.3).

- **Create the WebView** in Tauri `setup` with `WebviewUrl::External(origin)` where `origin` is the exact `ServerHandle::origin()` (optionally with a `smoke=1` query in test/smoke mode).
- **Navigation restriction (M4):** `on_navigation` MUST allow only the exact loopback origin (scheme `http`, host `127.0.0.1`, same port, no credentials). Other ports, `localhost`, HTTPS, subdomain lookalikes, userinfo/password, `file:`, `tauri:`, and `about:blank` MUST be denied. See `docs/api-design.md` §5 for an example shape.
- **Popup denial (M5):** `on_new_window` MUST return `NewWindowResponse::Deny`.
- **Tauri hardening (M6):** the application's Tauri config MUST set `withGlobalTauri: false`, include no capability files/permissions, and expose only a narrow allowlist of commands/plugins (none in v0.1.0). The package does not ship or enforce this configuration.
- **Content restrictions (M7/M8):** application routes MUST set `default-src 'self'` CSP, `cache-control: no-store`, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'` on served pages. Laravel Rust's `TrustHosts` rejects forged `Host` headers with `400` (framework/application configuration).
- **Authentication and CSRF:** application routes MUST require authentication on mutating endpoints and CSRF tokens on cookie/session-authenticated mutating routes (`docs/security.md` §5.7–§5.8).

The POC demonstrates these controls application-side; they are not capabilities of the package's public API in v0.1.0.

---

## 10. Server task ownership and runtime responsibilities

- **Single runtime:** no `#[tokio::main]`. Startup and final shutdown use `tauri::async_runtime::block_on`; the server task uses `tauri::async_runtime::spawn`. Tauri owns the global multi-thread Tokio runtime. The package does **not** create a second Tokio runtime.
- **Single start per process:** after validating the configuration, the package acquires a process-wide one-shot gate before listener binding or Laravel boot. It never releases that gate, including after a later startup error or shutdown. A second valid `DesktopServer::start()` attempt in the same process is rejected; a fresh process is required. This avoids multiple server handles competing over Laravel Rust's process-global tracing subscriber and `LogGuard` lifetime. Separate desktop processes remain independent.
- **Ownership:** `ServerHandle` owns the server task `JoinHandle` and the shutdown `oneshot::Sender`; cancellation is requested through the task's `JoinHandle::abort`. A `LogGuard` created by this package is moved into the server task and dropped when the task future completes; an `AlreadyInstalled` subscriber is externally owned and its installer must retain its own guard. `shutdown(self)` provides observable bounded graceful shutdown.
- **Tauri owns exit:** `app.run_return()` runs the event loop. On window close, `app_handle.exit`, or error, the event loop exits and the package calls `block_on(server.shutdown())`. Blocking here is safe because the event loop has already exited.
- **Drop policy:** `ServerHandle` implements `Drop`. If the caller drops a live handle without first confirming shutdown, `Drop` requests task cancellation through `abort()`. `Drop` cannot await task termination or report success. Any `LogGuard` created by the package is task-owned, so it remains alive until the task future is actually destroyed. A non-yielding task may not observe cancellation until it yields; process termination is the only hard cutoff. Normal application exit must still call and inspect `shutdown()`.

---

## 11. Graceful shutdown and failure handling

### 11.1 Shutdown phases (bounded)

`ServerHandle::shutdown()` runs two phases, each bounded by a per-phase deadline (`SHUTDOWN_TIMEOUT = 5s` in the POC; worst-case total `2 × SHUTDOWN_TIMEOUT`):

1. **Graceful shutdown:** send the shutdown signal, await the server task as it stops accepting and drains in-flight requests (Axum `with_graceful_shutdown`).
2. **Forced cancellation:** if phase 1 times out, `task.abort()` and await again as the task reaches cancellation points.

### 11.2 Termination outcomes

| Outcome | Handle consumed? | Package-created LogGuard dropped? | Caller action |
|---------|------------------|-------------------|---------------|
| Clean drain within deadline | Yes | Yes, when the task exits | None. |
| Server error within deadline | Yes | Yes, when the task exits | Handle/report `DesktopError::Runtime` via `ShutdownError::Server`. |
| Timeout, task aborts and terminates | Yes | Yes, when the task exits | Report `ShutdownError::Server(DesktopError::Runtime(...))` with a shutdown-timeout message; retry optional. |
| Double timeout (task stuck, non-yielding) | **No** — returned as `Unconfirmed` | **No** — task still owns it | Retry shutdown. If the returned handle is dropped, `Drop` requests cancellation again; a non-yielding task may remain until it yields or the process exits. |

### 11.3 What graceful shutdown does NOT do (documented gaps)

The independent server only drains in-flight HTTP connections. It does **not** wait for:
- Laravel background tasks (`Shutdown::background()` / `background_finished()` — `pub(crate)`).
- Laravel ticks / shutdown ticks (`ticks::start()` / `Ticking::finish()` — `pub(crate)`; `host()` stays `None`).
- Database pool shutdown (`close_database()` / `DatabaseManager::shutdown()` — reachable only via private container path).

These are deferred capabilities (§13). The package must not claim it performs them.

### 11.4 Failure handling

- Startup failure (`try_create`, `boot`, `init_logging`, environment validation) returns `DesktopError::Startup`; listener binding/I/O failures return `DesktopError::Io`; any owned resources are cleaned up before returning. No `ServerHandle` is returned and nothing is left running.
- **Readiness timeout leaves the server running.** The caller should explicitly call `ServerHandle::shutdown()` to obtain a bounded, observable result. Dropping the handle is a safety fallback: its `Drop` implementation requests cancellation, while any package-created `LogGuard` remains task-owned until the task exits. Required sequence after `wait_for_ready` returns an error:
  ```rust
  match server.shutdown().await {
      Ok(()) => {}
      Err(ShutdownError::Server(error)) => {
          // Termination is confirmed, but report the server failure.
          eprintln!("server shutdown reported: {error}");
      }
      Err(ShutdownError::Unconfirmed { server, .. }) => {
          // The task may still be running. Retry shutdown; if it is still
          // unconfirmed, dropping the returned handle requests cancellation.
          // Any package-created LogGuard remains task-owned until it exits.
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
  ```
- Shutdown that cannot confirm termination returns `ShutdownError::Unconfirmed` with the still-owned `ServerHandle`. Dropping that handle requests cancellation; it does not synchronously confirm task termination. Any package-created `LogGuard` remains task-owned until the task actually exits. Process exit is the hard cutoff for a task that never yields.

---

## 12. Configuration responsibilities

| Configuration | Owner | Mechanism | v0.1.0 status |
|---------------|-------|-----------|---------------|
| Bind address / port | Package | `127.0.0.1:0` fixed; non-loopback rejected | Implemented (POC pattern) |
| `APP_BASE_PATH` | Application supplies path; package validates and applies it | Required absolute prepared Laravel runtime root; canonicalized and set before `try_create()` | Proposed; not proven by POC |
| `APP_URL` | Package | Derived from bound port, set before `try_create()` | Implemented (POC pattern) |
| `APP_ENV`, `APP_DEBUG` | Package (fixed) | `production`/`false`; overrides deferred to v0.1.0+ | Fixed (v0.1.0) |
| `APP_KEY` | Package (fresh per instance) | `Encrypter::generate_key` | Implemented (POC pattern) — persistent encryption-dependent state unsupported across launches; no cross-launch key persistence |
| Cache/session/queue | Package | In-memory drivers; not overridable through `extra_env` or `database_env` | Implemented (POC pattern) |
| Logging channel/level | Package (fixed) | `stderr`/`warn` via `init_logging()`; overrides deferred to v0.1.0+ | Fixed (v0.1.0) |
| Additional env (`extra_env`) | Package (allowlist) / Application (values) | Explicit v0.1.0 allowlist: `APP_NAME` only; any other key (fixed keys or database keys) rejected with `DesktopError::Startup` | Fixed allowlist (v0.1.0) |
| Database settings (`database_env`) | Application (values) / Package (allowlist) | Reviewed allowlist for Laravel Rust's default connection: `DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`; any other key rejected. Application must enable the matching Laravel Rust database Cargo feature. Values may contain credentials; never logged (M12). | Supported via allowlist (v0.1.0); named/custom connections are application/framework-owned; DB pool shutdown unavailable (§11.3) |
| Health path | Laravel Rust | `/up` compiled into router | Consumed by package |
| Routes (business) | Application | Registered by the application's routing | Application responsibility |
| Authentication / CSRF | Application | Route/middleware-level auth; CSRF tokens required for cookie/session-auth mutations; not provided by package | Requirement, unresolved |
| CSP headers (M7) | Application (index page) | `default-src 'self'`, etc. | Application requirement (POC pattern; not package-enforced) |
| WebView navigation restriction (M4) | Application (required Tauri integration) | `on_navigation` exact-origin guard derived from `ServerHandle::origin()` | Mandatory application requirement (not package-enforced; §3.3, §9) |
| Popup denial (M5) | Application (required Tauri integration) | `on_new_window` returns `NewWindowResponse::Deny` | Mandatory application requirement (not package-enforced; §3.3, §9) |
| Tauri capabilities/commands (M6) | Application (`tauri.conf.json`) | `withGlobalTauri: false`, empty capabilities, allowlisted commands | Mandatory application requirement (not package-enforced; §3.3, §9) |

---

## 13. Supported and deferred capabilities

### Supported in v0.1.0

- Loopback-only ephemeral port binding (`127.0.0.1:0`).
- Laravel Rust `try_create()` → `boot()` → `init_logging()` → `into_router()`.
- `axum::serve` + `with_graceful_shutdown` on Tauri's runtime.
- `GET /up` readiness polling with timeout.
- Two-phase bounded graceful shutdown with unconfirmed-handle retention.
- One validated `DesktopServer::start()` attempt per process to avoid conflicting process-global logging lifetimes.
- `LogGuard` created by the package is held by the server task; if a subscriber is already installed, its external owner retains its own guard.
- Isolated environment; allowlisted `extra_env` (`APP_NAME` only); reviewed `database_env` allowlist for configuring Laravel Rust's default database connection; fresh `APP_KEY` per instance (persistent encryption-dependent state unsupported across launches; ordinary unencrypted persistent storage can be configured through `database_env`); no ambient `.env` leakage.
- Error types for startup/shutdown; `ServerHandle` self-consuming `shutdown()`.
- Required absolute `app_base_path`, validated and applied as `APP_BASE_PATH` before Laravel boot.

**Not provided by the package (application-owned):** WebView creation, `on_navigation`/`on_new_window` guards, Tauri configuration/hardening, CSP headers, and application authentication/CSRF middleware. These are mandatory application integration requirements (§3.3, §9); using `DesktopServer` alone does not enforce them.

### Deferred (post-v0.1.0)

- Connection limits, idle timeout, request-body timeout/`408`, forced shutdown cutoff — require Laravel Rust public server-lifecycle APIs.
- Background-task tracking, shutdown ticks, `Host::Server` context, database pool shutdown — private in Laravel Rust 0.6.0.
- Concrete authentication mechanism and CSRF helpers for local API endpoints.
- WebView creation / Tauri integration helper API (application-owned in v0.1.0).
- Named/custom database connection inputs beyond Laravel Rust's environment-configured default connection.
- End-to-end SQLite migration/persistence tooling, validation, and packaging. Applications must still resolve a stable per-user application-data directory, create it, and pass an absolute SQLite file URL; relative CWD-based database paths are not a production desktop configuration.
- Persisted `APP_KEY` / cross-launch encrypted application state — v0.1.0 generates a fresh key per instance, so encryption-dependent data does not survive a restart (ordinary unencrypted persistent storage can be configured through `database_env`).
- Mobile, WebView2/WKWebView verification, packaging/updater, tray, notifications.
- Unix-domain socket binding.

---

## 14. Proposed component boundaries

```
┌──────────────────────────────────────────────────────────────┐
│  Tauri app (frontend + tauri.conf.json)                      │
│  └─ WebView loads http://127.0.0.1:<port> (guards: app-owned)│
└──────────────────┬───────────────────────────────────────────┘
                   │ IPC (allowlisted commands only)
                   ▼
┌──────────────────────────────────────────────────────────────┐
│  laravel-rust-desktop (integration layer)                    │
│  ├─ DesktopServer   : bind 127.0.0.1:0 internally, configure, boot, start serving │
│  ├─ ServerHandle    : own task control handles; task owns LogGuard, bounded shutdown │
│  ├─ wait_for_ready  : GET /up polling                                             │
│  └─ DesktopError    : Io / Startup; ShutdownError: Server / Unconfirmed   │
└──────────────┬────────────────────────────────────────────────┘
               │ serves Axum router (HTTP/1, loopback only)
               ▼
┌──────────────────────────────────────────────────────────────┐
│  Laravel Rust (laravel-rust 0.6.0, public API only)          │
│  ├─ ApplicationBuilder::try_create()                         │
│  ├─ Application::boot()                                      │
│  ├─ Application::init_logging() → LogGuard                   │
│  ├─ Application::into_router() → axum::Router                │
│  └─ routes incl. GET /up (health)                            │
└──────────────────────────────────────────────────────────────┘
```

---

## 15. Lifecycle diagram (Mermaid)

```mermaid
sequenceDiagram
    participant PKG as laravel-rust-desktop
    participant LR as Laravel Rust (0.6.0)
    participant APP as Tauri application (WebView owner)
    participant TAU as Tauri 2 runtime
    participant WV as WebView

    note over APP,PKG: Pre-start path-resolution pattern shown. For AppHandle::path(), build Tauri first and perform backend startup inside setup before creating the WebView (see §5.2).
    APP->>APP: 0. Resolve/prepare Laravel runtime root + per-user data directory; construct DesktopConfig
    PKG->>PKG: 1. Validate app_base_path + allowlists; acquire single-start gate
    PKG->>PKG: 2. Bind listener on 127.0.0.1:0; set APP_BASE_PATH and APP_URL
    PKG->>LR: 3. ApplicationBuilder::try_create()
    PKG->>LR: 4. application.boot()
    PKG->>LR: 5. application.init_logging() -> optional LogGuard
    PKG->>LR: 6. application.into_router() -> Axum Router
    PKG->>TAU: 7. spawn axum::serve(listener, router).with_graceful_shutdown()
    PKG->>PKG: 8. wait_for_ready() polls GET /up until 200
    APP->>TAU: 9. Tauri setup: create WebView(WebviewUrl::External(origin))
    APP->>WV: 10. MUST enforce on_navigation exact-origin + on_new_window Deny; load origin
    WV-->>LR: 11. HTTP requests over loopback (GET /up, /api/...)
    LR-->>WV: 12. HTML/JSON responses

    note right of APP: Step 10 and tauri.conf hardening are application-owned; package cannot enforce (§9)
    note right of TAU: User closes window / app_handle.exit()
    TAU->>TAU: 13. app.run_return() returns (event loop exits)
    APP->>PKG: 14. block_on(server.shutdown())
    PKG->>PKG: 15. Phase 1: graceful drain (bounded)
    alt drain completes
        PKG->>PKG: 16a. Drop LogGuard; consume handle
    else timeout
        PKG->>PKG: 16b. Phase 2: task.abort() + await (bounded)
        alt still stuck
            PKG-->>PKG: 16c. Unconfirmed: return ServerHandle; dropping it requests cancellation
        else abort terminates
            PKG->>PKG: 16d. Drop LogGuard; report shutdown timeout (ShutdownError::Server)
        end
    end
```

---

## 16. Open questions (recorded, not expanded)

These are design decisions that v0.1.0 does **not** implement. They are recorded here so they do not get lost, but they are explicitly out of scope for this documentation-only PR.

1. **Authentication:** What mechanism authenticates local callers to the loopback HTTP API? Loopback binding does not authenticate local processes (see `docs/security.md`). Requirements only; no implementation proposed.
2. **Configuration overrides:** Should applications be able to override `APP_ENV`, `APP_DEBUG`, or `LOG_LEVEL`, or extend the reviewed `extra_env`/`database_env` allowlists, without breaking the isolated-environment guarantee? v0.1.0 keeps these fixed/allowlisted.
3. **Cross-platform verification:** WebView2 (Windows) and WKWebView (macOS) readiness and navigation behavior are untested; Linux/WebKitGTK is the only verified platform.
4. **Multiple server instances:** Not supported in v0.1.0 within one process: after configuration validation, the process-wide start gate rejects concurrent and subsequent valid starts, including after shutdown. Separate desktop processes can bind independent ephemeral ports. Revisit in a later version only with process-scoped logging ownership and lifecycle tests.
5. **Readiness timeout default:** Is 10s (POC) appropriate for all platforms, or should it be configurable?
6. **Shutdown timeout default:** Is `2 × 5s` worst-case acceptable for desktop exit UX?
7. **Framework API request:** Should the project request a public `serve_with_shutdown(listener, shutdown)` equivalent from Laravel Rust to close the lifecycle gaps (§11, §13)?
8. **WebView integration helper:** Should a future version provide a Tauri helper that installs the exact-origin navigation guard and popup denial? v0.1.0 leaves this application-owned (§9); the package API cannot enforce it today.

---

## 17. Conventions followed

- Documentation-only: no `src/` changes, no `Cargo.toml` dependency changes, no `poc/` changes.
- No new dependencies introduced by this document; the production crate will add `axum`, `hyper`, `hyper-util`, `tokio`, `tauri`, `url` versions compatible with Laravel Rust 0.6.0's locked versions to avoid duplicating dependency versions.
- The POC (`poc/`) remains a separate, unpublished feasibility crate; nothing here modifies it.
