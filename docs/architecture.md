# Architecture: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Design proposal — documentation only. No production code is implemented or modified by this document.

---

## 1. Purpose and scope

This document defines the initial production architecture for `laravel-rust-desktop` v0.1.0, the Rust-side Tauri 2 integration layer for Laravel Rust desktop applications.

It establishes a technically justified design baseline **before** production implementation begins. The crate currently exposes no public API (see `src/lib.rs`); this document proposes one in `docs/api-design.md` and the security model in `docs/security.md`.

### 1.1 What this document does

- Defines package responsibilities and boundaries.
- Describes the relationship between Laravel Rust, Tauri 2, and the WebView.
- Documents the application construction and boot sequence, dynamic loopback port allocation, `APP_URL`, server startup/readiness, WebView startup, server task ownership, graceful shutdown, configuration, and component boundaries.
- Lists supported and deferred capabilities.
- Includes a Mermaid lifecycle diagram.

### 1.2 What this document does not do

- It does **not** implement the production API or modify Rust application code.
- It does **not** claim full lifecycle parity with Laravel Rust's native `serve` command. That parity is **not achievable** with Laravel Rust 0.6.0 public APIs (see the audit in `AUDIT-INDEPENDENT-SERVER-LIFECYCLE.md`).
- It does **not** cover mobile, packaging/updater, notifications, tray, SQLite, or non-loopback binding. Those are deferred.

---

## 2. Evidence base: POC proves, architecture proposes, unverified

The feasibility POC at `poc/` (`laravel-rust-tauri-poc`, v0.0.0, `publish = false`) depends on `laravel-rust = "=0.6.0"` and `tauri = "=2.13.1"`. All 8 POC tests pass and a headless WebView smoke test is available.

| Area | What the POC proves | What this architecture proposes | What remains unverified |
|------|---------------------|---------------------------------|-------------------------|
| Loopback bind | `BoundLoopback::bind()` binds `127.0.0.1:0`, rejects non-loopback and address conflicts; port reserved before boot. | Same mechanism, bound internally by `DesktopServer::start` (not caller-facing). | None — proven. |
| App construction + boot | `try_create()` → `boot()` → `into_router()` works; `APP_URL` set from dynamic port. | Same sequence, plus `init_logging()` with retained `LogGuard`. | `init_logging()` under concurrent subscribers (degraded path proven only in tests). |
| HTTP serving | `axum::serve` + `with_graceful_shutdown` serves the router on Tauri's runtime; in-flight requests drain. | Same (Approach A). | Connection limits, idle timeout, body timeout — unavailable from public APIs. |
| Readiness | `GET /up` polling detects readiness and timeouts. | Same. | Readiness under cold boot on slow hardware (Windows WebView2, macOS WKWebView). |
| WebView startup | Tauri window loads `http://127.0.0.1:<port>` via `WebviewUrl::External`; navigation restricted to exact origin; popups denied. | Same. | Cross-platform WebView behavior (WebKitGTK verified; WebView2/WKWebView not tested). |
| IPC | `__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows")` denied; `withGlobalTauri: false`, no capabilities. | Same, allowlisted commands only. | Narrow command allowlist design for privileged local APIs. |
| Shutdown | Two-phase shutdown (graceful drain + forced cancellation) with unconfirmed-handle retention. | Same. | Forced cutoff below framework level; DB/tick/background shutdown coordination. |
| Auth / CSRF | None implemented; routes unauthenticated. | Application-level auth on mutating routes (requirement, not implementation). | Any concrete authentication mechanism. |

**Bottom line:** The POC demonstrates smoke-level HTTP serve/shutdown and WebView integration only. The production architecture adopts the POC's proven mechanisms (Approach A: `into_router()` + `axum::serve`) and explicitly documents the lifecycle gaps that Laravel Rust 0.6.0 public APIs cannot close.

---

## 3. Package responsibilities and boundaries

`laravel-rust-desktop` is the **integration layer** between a Laravel Rust application and a Tauri 2 desktop shell. It owns the Rust-side desktop lifecycle; it does not own the Laravel application business logic, the Tauri frontend, or the WebView rendering engine.

### 3.1 In scope for v0.1.0

| Responsibility | Owner | Notes |
|----------------|-------|-------|
| Bind ephemeral loopback port `127.0.0.1:0` before Laravel configures | `laravel-rust-desktop` | Reserves the port; derives `APP_URL`/`origin`. |
| Construct and boot the Laravel Rust application | `laravel-rust-desktop` calls `laravel-rust` | `try_create()` → `boot()` → `init_logging()` → `into_router()`. |
| Serve the Axum router on Tauri's Tokio runtime | `laravel-rust-desktop` | Approach A: `axum::serve` + `with_graceful_shutdown`; no second runtime. |
| Readiness detection via `GET /up` | `laravel-rust-desktop` | Polls loopback until 200 or timeout. |
| Own the server task and `LogGuard` for process lifetime | `laravel-rust-desktop` | `ServerHandle` consumes itself on shutdown; guard dropped only after confirmed termination. |
| Graceful shutdown on Tauri exit | `laravel-rust-desktop` | `block_on(server.shutdown())` after `app.run_return()` returns. |
| WebView navigation restriction to the loopback origin | `laravel-rust-desktop` (via Tauri `on_navigation`) | Exact-origin match; credentials/other ports/HTTPS/non-HTTP denied. |
| Deny new WebView windows (popups) | `laravel-rust-desktop` (via Tauri `on_new_window`) | `NewWindowResponse::Deny`. |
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

---

## 4. Relationship between Laravel Rust, Tauri 2, and the WebView

```
┌─────────────────────────────────────────────────────────────┐
│                    Desktop Process                          │
│  ┌──────────────┐  ┌───────────────────────────────────┐   │
│  │  Tauri 2     │  │  WebView (WebKitGTK / WebView2 /   │   │
│  │  runtime     │  │  WKWebView) — renders HTML/JS     │   │
│  │  (event loop │  │  loads http://127.0.0.1:<port>    │   │
│  │  + Tokio)    │  │  restricted to loopback origin    │   │
│  └──────┬───────┘  └───────────────────────────────────┘   │
│         │                                                    │
│         │ IPC (allowlisted commands only)                    │
│         ▼                                                    │
│  ┌───────────────────────────────────────────────────┐      │
│  │  laravel-rust-desktop (this crate)                │      │
│  │  ┌─────────────┐  ┌─────────────────────────────┐ │      │
│  │  │ ServerHandle│  │  BoundLoopback (127.0.0.1:0)│ │      │
│  │  │ - task      │  │  - reserves port, derives   │ │      │
│  │  │ - log guard │  │    APP_URL + origin         │ │      │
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
- **Tauri 2** provides the desktop runtime (global multi-thread Tokio), the event loop (`app.run_return()`), the WebView window, and IPC. Tauri owns the runtime; the package's server task is spawned on `tauri::async_runtime`.
- **The WebView** loads the local Laravel URL (`WebviewUrl::External`) and is restricted to the exact loopback origin. It is a renderer, not a security boundary for the HTTP API (see `docs/security.md`).

---

## 5. Application construction and boot sequence

The package performs these steps **before** Tauri owns the event loop, using `tauri::async_runtime::block_on` for async work:

1. **Bind loopback.** `BoundLoopback::bind()` binds `StdTcpListener` on `127.0.0.1:0`, sets it non-blocking, reads the assigned port, and builds `base_url` (`http://127.0.0.1:<port>`) and `origin` (`Url`). Binding before Laravel configures reserves the port and lets `APP_URL` contain the real dynamic port.
2. **Configure environment.** Validate `DesktopConfig::extra_env` against the explicit v0.1.0 allowlist (`APP_NAME` only; any other key returns `DesktopError::Startup` before boot), then build an isolated `Env` (no ambient `.env`/host variables) with `APP_ENV=production`, `APP_DEBUG=false`, a freshly generated `APP_KEY`, `APP_URL=<base_url>`, in-memory cache/session/queue, and `LOG_CHANNEL=stderr`. Allowlisted values cannot override these fixed settings.
3. **Construct application.** `ApplicationBuilder::try_create()` → `Application`.
4. **Boot.** `application.boot().await`.
5. **Initialize logging.** `application.init_logging()` returns a `LogGuard`; the package holds it for the entire backend lifetime. If a subscriber is already installed (`AlreadyInstalled`), logging degrades gracefully to the existing subscriber rather than failing startup.
6. **Build router.** `application.into_router()` → `axum::Router` (includes kernel layers: tracing, `RequestId`, health fast-path, body-limit disabling).
7. **Adapt listener.** Convert the `StdTcpListener` to `tokio::net::TcpListener` via `TcpListener::from_std`.
8. **Spawn server.** On `tauri::async_runtime`, spawn `axum::serve(listener, router).with_graceful_shutdown(shutdown_rx)`. The server task and `LogGuard` are owned by `ServerHandle`.
9. **Readiness.** Poll `GET <origin>/up` over raw TCP until status 200 or timeout. Only then proceed to open the WebView.
10. **Open WebView.** Tauri `setup` creates a window with `WebviewUrl::External(entry_url)`, `on_navigation` restricted to the exact origin, `on_new_window` deny.

The POC proves steps 1–4, 6–9, and 10. Step 5 (`init_logging` + guard retention) is proven in POC tests; the degraded `AlreadyInstalled` path is documented but not production-hardened.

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

- `APP_URL` is set to the bound loopback base URL (`http://127.0.0.1:<port>`) **before** `try_create()`, so Laravel's URL generation, redirect logic, and health-check origin all use the dynamic port.
- The environment is isolated from ambient variables and `.env` files to prevent accidental changes to the security posture (the POC does this via `Env::from_iter` + `replace_env`). `extra_env` is allowlist-only (`APP_NAME`); any other key is rejected, so it cannot override fixed configuration.
- `APP_ENV=production`, `APP_DEBUG=false` are fixed by the package for v0.1.0; overrides are deferred to a future version.

---

## 8. HTTP server startup and readiness detection

- **Transport:** Approach A — `axum::serve` (HTTP/1) over the independently bound listener, with `with_graceful_shutdown` on a Tauri-owned `oneshot`. This is the POC's proven approach. Approach B (raw `http1::Builder::serve_connection`) was evaluated in the audit and rejected: it adds complexity without closing any capability gap.
- **Readiness:** `wait_for_ready(origin, timeout)` polls `GET /up` over raw TCP until HTTP 200 or timeout elapses. Laravel Rust's health route (`/up`) is compiled into the router and has a kernel fast-path.
- **Timeout:** bounded; on timeout the caller retains the `ServerHandle` and may retry or shut down. The POC uses 10s startup timeout.
- **What readiness does not prove:** full framework lifecycle (ticks, DB, background work) — those are unavailable in the independent approach (see §11).

---

## 9. WebView startup and local application loading

- After readiness is confirmed, Tauri `setup` opens a `WebviewWindowBuilder` with `WebviewUrl::External(entry_url)` where `entry_url` is the loopback origin (optionally with a `smoke=1` query in test/smoke mode).
- **Navigation restriction:** `on_navigation` allows only the exact loopback origin (scheme `http`, host `127.0.0.1`, same port, no credentials). Other ports, `localhost`, HTTPS, subdomain lookalikes, userinfo/password, `file:`, `tauri:`, `about:blank` are denied.
- **Popup denial:** `on_new_window` returns `NewWindowResponse::Deny`.
- **Tauri config:** `withGlobalTauri: false`, no capability files, no permissions, no custom commands/plugins in v0.1.0. IPC is allowlisted to specific commands only (none defined in v0.1.0 beyond the default denial).
- **Content restrictions:** the index page sets `default-src 'self'` CSP, `cache-control: no-store`, `object-src 'none'`, `base-uri 'none'`, `frame-ancestors 'none'`. Laravel Rust's `TrustHosts` rejects forged `Host` headers with `400`.

---

## 10. Server task ownership and runtime responsibilities

- **Single runtime:** no `#[tokio::main]`. Startup and final shutdown use `tauri::async_runtime::block_on`; the server task uses `tauri::async_runtime::spawn`. Tauri owns the global multi-thread Tokio runtime. The package does **not** create a second Tokio runtime.
- **Ownership:** `ServerHandle` owns the server `JoinHandle`, the shutdown `oneshot::Sender`, and the `LogGuard`. `shutdown(self)` consumes the handle so a caller cannot accidentally drop it after an unconfirmed attempt.
- **Tauri owns exit:** `app.run_return()` runs the event loop. On window close, `app_handle.exit`, or error, the event loop exits and the package calls `block_on(server.shutdown())`. Blocking here is safe because the event loop has already exited.
- **Exit coordination:** On error paths, `std::process::exit` is used as the final cutoff (it does not run destructors, so an unconfirmed `ServerHandle` is retained via `std::mem::forget` to avoid detaching the task or dropping the `LogGuard` while the task may run).

---

## 11. Graceful shutdown and failure handling

### 11.1 Shutdown phases (bounded)

`ServerHandle::shutdown()` runs two phases, each bounded by a per-phase deadline (`SHUTDOWN_TIMEOUT = 5s` in the POC; worst-case total `2 × SHUTDOWN_TIMEOUT`):

1. **Graceful shutdown:** send the shutdown signal, await the server task as it stops accepting and drains in-flight requests (Axum `with_graceful_shutdown`).
2. **Forced cancellation:** if phase 1 times out, `task.abort()` and await again as the task reaches cancellation points.

### 11.2 Termination outcomes

| Outcome | Handle consumed? | LogGuard dropped? | Caller action |
|---------|------------------|-------------------|---------------|
| Clean drain within deadline | Yes | Yes | None. |
| Server error within deadline | Yes | Yes | Handle/report `DesktopError::Runtime` via `ShutdownError::Server`. |
| Timeout, task aborts and terminates | Yes | Yes | Report `ShutdownError::Server(DesktopError::Runtime(...))` with a shutdown-timeout message; retry optional. |
| Double timeout (task stuck, non-yielding) | **No** — returned as `Unconfirmed` | **No** — retained | Retain handle, retry shutdown, or `process::exit` as final cutoff (`ShutdownError::Unconfirmed`). |

### 11.3 What graceful shutdown does NOT do (documented gaps)

The independent server only drains in-flight HTTP connections. It does **not** wait for:
- Laravel background tasks (`Shutdown::background()` / `background_finished()` — `pub(crate)`).
- Laravel ticks / shutdown ticks (`ticks::start()` / `Ticking::finish()` — `pub(crate)`; `host()` stays `None`).
- Database pool shutdown (`close_database()` / `DatabaseManager::shutdown()` — reachable only via private container path).

These are deferred capabilities (§13). The package must not claim it performs them.

### 11.4 Failure handling

- Startup failure (`try_create`, `boot`, `init_logging`, environment validation) returns `DesktopError::Startup`; listener binding/I/O failures return `DesktopError::Io`; any owned resources are cleaned up before returning. No `ServerHandle` is returned and nothing is left running.
- **Readiness timeout leaves the server running.** The caller owns cleanup: it must explicitly call `ServerHandle::shutdown()` rather than drop the handle (dropping detaches the server task and drops the `LogGuard` while the task may still run). Required sequence after `wait_for_ready` returns an error:
  ```rust
  match server.shutdown().await {
      Ok(()) => {}
      Err(ShutdownError::Server(e)) => {
          // Termination confirmed; the server error is reported elsewhere.
          let _ = e;
      }
      Err(ShutdownError::Unconfirmed { server, .. }) => {
          // The task may still be running. Retry shutdown; if it is still
          // unconfirmed, retain the handle until process termination (or use
          // process::exit as the final cutoff) — do not discard the handle.
          match server.shutdown().await {
              Ok(()) => {}
              Err(ShutdownError::Server(e)) => {
                  let _ = e;
              }
              Err(ShutdownError::Unconfirmed { server, .. }) => {
                  std::mem::forget(server);
                  std::process::exit(1);
              }
          }
      }
  }
  return Err(error.into());
  ```
- Shutdown that cannot confirm termination returns `ShutdownError::Unconfirmed` with the still-owned `ServerHandle`; dropping that handle would detach the task and drop the `LogGuard`. Process exit is the only remaining cutoff.

---

## 12. Configuration responsibilities

| Configuration | Owner | Mechanism | v0.1.0 status |
|---------------|-------|-----------|---------------|
| Bind address / port | Package | `127.0.0.1:0` fixed; non-loopback rejected | Implemented (POC pattern) |
| `APP_URL` | Package | Derived from bound port, set before `try_create()` | Implemented (POC pattern) |
| `APP_ENV`, `APP_DEBUG` | Package (fixed) | `production`/`false`; overrides deferred to v0.1.0+ | Fixed (v0.1.0) |
| `APP_KEY` | Package (fresh per instance) | `Encrypter::generate_key` | Implemented (POC pattern) — persistent encryption-dependent state unsupported across launches; no cross-launch key persistence |
| Cache/session/queue | Package | In-memory drivers; not overridable through `extra_env` | Implemented (POC pattern) |
| Logging channel/level | Package (fixed) | `stderr`/`warn` via `init_logging()`; overrides deferred to v0.1.0+ | Fixed (v0.1.0) |
| Additional env (`extra_env`) | Package (allowlist) / Application (values) | Explicit v0.1.0 allowlist: `APP_NAME` only; any other key (e.g. `DB_CONNECTION`) rejected with `DesktopError::Startup` | Fixed allowlist (v0.1.0) |
| Health path | Laravel Rust | `/up` compiled into router | Consumed by package |
| Routes (business) | Application | Registered by the application's routing | Application responsibility |
| Authentication | Application | Route/middleware-level; not provided by package | Requirement, unresolved |
| CSP headers | Application (index page) | `default-src 'self'`, etc. | Implemented (POC pattern) |
| Tauri capabilities/commands | Package (Tauri config) | `withGlobalTauri: false`, empty capabilities, allowlisted commands | Proposed |

---

## 13. Supported and deferred capabilities

### Supported in v0.1.0

- Loopback-only ephemeral port binding (`127.0.0.1:0`).
- Laravel Rust `try_create()` → `boot()` → `init_logging()` → `into_router()`.
- `axum::serve` + `with_graceful_shutdown` on Tauri's runtime.
- `GET /up` readiness polling with timeout.
- WebView loads the loopback origin; navigation restricted to exact origin; popups denied.
- Two-phase bounded graceful shutdown with unconfirmed-handle retention.
- `LogGuard` held for backend lifetime; degraded `AlreadyInstalled` path.
- Isolated environment; allowlisted `extra_env` (`APP_NAME` only); fresh `APP_KEY` per instance (persistent encryption-dependent state unsupported across launches; ordinary unencrypted persistent storage may still work depending on application storage configuration); no ambient `.env` leakage.
- Error types for startup/shutdown; `ServerHandle` self-consuming `shutdown()`.

### Deferred (post-v0.1.0)

- Connection limits, idle timeout, request-body timeout/`408`, forced shutdown cutoff — require Laravel Rust public server-lifecycle APIs.
- Background-task tracking, shutdown ticks, `Host::Server` context, database pool shutdown — private in Laravel Rust 0.6.0.
- Concrete authentication mechanism for local API endpoints.
- Persisted `APP_KEY` / cross-launch encrypted application state — v0.1.0 generates a fresh key per instance, so encryption-dependent data does not survive a restart (ordinary unencrypted persistent storage may still work depending on application storage configuration).
- Mobile, WebView2/WKWebView verification, packaging/updater, tray, notifications.
- Unix-domain socket binding.

---

## 14. Proposed component boundaries

```
┌──────────────────────────────────────────────────────────────┐
│  Tauri app (frontend + tauri.conf.json)                      │
│  └─ WebView loads http://127.0.0.1:<port>  (navigation guard)│
└──────────────────┬───────────────────────────────────────────┘
                   │ IPC (allowlisted commands only)
                   ▼
┌──────────────────────────────────────────────────────────────┐
│  laravel-rust-desktop (integration layer)                    │
│  ├─ DesktopServer   : bind 127.0.0.1:0 internally, configure, boot, start serving │
│  ├─ ServerHandle    : own task + LogGuard, bounded shutdown                        │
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
    participant TAU as Tauri 2 runtime
    participant WV as WebView

    PKG->>PKG: 1. BoundLoopback::bind() on 127.0.0.1:0
    PKG->>PKG: 2. Build isolated Env; APP_URL=http://127.0.0.1:<port>
    PKG->>LR: 3. ApplicationBuilder::try_create()
    PKG->>LR: 4. application.boot()
    PKG->>LR: 5. application.init_logging() -> LogGuard (retained)
    PKG->>LR: 6. application.into_router() -> Axum Router
    PKG->>TAU: 7. spawn axum::serve(listener, router).with_graceful_shutdown()
    PKG->>PKG: 8. wait_for_ready() polls GET /up until 200
    PKG->>TAU: 9. Tauri setup: WebviewWindow(WebviewUrl::External(origin))
    TAU->>WV: 10. Load local Laravel URL; navigation restricted to origin
    WV-->>LR: 11. HTTP requests over loopback (GET /up, /api/...)
    LR-->>WV: 12. HTML/JSON responses

    note right of TAU: User closes window / app_handle.exit()
    TAU->>TAU: 13. app.run_return() returns (event loop exits)
    PKG->>PKG: 14. block_on(server.shutdown())
    PKG->>PKG: 15. Phase 1: graceful drain (bounded)
    alt drain completes
        PKG->>PKG: 16a. Drop LogGuard; consume handle
    else timeout
        PKG->>PKG: 16b. Phase 2: task.abort() + await (bounded)
        alt still stuck
            PKG-->>PKG: 16c. Unconfirmed: return ServerHandle; caller retains or process::exit
        else abort terminates
            PKG->>PKG: 16d. Drop LogGuard; report shutdown timeout (ShutdownError::Server)
        end
    end
```

---

## 16. Open questions (recorded, not expanded)

These are design decisions that v0.1.0 does **not** implement. They are recorded here so they do not get lost, but they are explicitly out of scope for this documentation-only PR.

1. **Authentication:** What mechanism authenticates local callers to the loopback HTTP API? Loopback binding does not authenticate local processes (see `docs/security.md`). Requirements only; no implementation proposed.
2. **Configuration overrides:** How do applications override `APP_ENV`, `APP_DEBUG`, `LOG_LEVEL`, or extra env without breaking the isolated-environment guarantee?
3. **Cross-platform verification:** WebView2 (Windows) and WKWebView (macOS) readiness and navigation behavior are untested; Linux/WebKitGTK is the only verified platform.
4. **Multiple server instances:** Can two desktop apps bind loopback ephemeral ports simultaneously? (Yes, ephemeral ports differ; `APP_URL` differs per instance — no conflict expected, but untested.)
5. **Readiness timeout default:** Is 10s (POC) appropriate for all platforms, or should it be configurable?
6. **Shutdown timeout default:** Is `2 × 5s` worst-case acceptable for desktop exit UX?
7. **Framework API request:** Should the project request a public `serve_with_shutdown(listener, shutdown)` equivalent from Laravel Rust to close the lifecycle gaps (§11, §13)?

---

## 17. Conventions followed

- Documentation-only: no `src/` changes, no `Cargo.toml` dependency changes, no `poc/` changes.
- No new dependencies introduced by this document; the production crate will add `axum`, `hyper`, `hyper-util`, `tokio`, `tauri`, `url` versions compatible with Laravel Rust 0.6.0's locked versions (see audit §2.2 on dependency duplication).
- The POC (`poc/`) remains a separate, unpublished feasibility crate; nothing here modifies it.
- The untracked `AUDIT-INDEPENDENT-SERVER-LIFECYCLE.md` is preserved and not overwritten.
