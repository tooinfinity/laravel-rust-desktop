# Laravel Rust + Tauri 2 feasibility POC

Isolated proof of concept for serving a Laravel Rust application from a Tauri 2
desktop shell over loopback HTTP. This is experimental evidence, not the final
`laravel-rust-desktop` public API.

> **Important:** This POC runs an **independent Axum server lifecycle** — it
> boots `laravel-rust` 0.6.0 via `Application::into_router()` and serves the
> router itself. It does **not** provide Laravel Rust's native server lifecycle,
> and it is **not** yet the production package API. See "Independent server
> lifecycle — limitations" below.

## Scope

Proven:

- Bind an ephemeral loopback port (`127.0.0.1:0`) before configuring Laravel so
  `APP_URL` contains the reserved dynamic port.
- Boot `laravel-rust` 0.6.0 with `Application::try_create()`, `boot().await`,
  `init_logging()` (holding the returned `LogGuard` for the backend lifetime),
  and `into_router()`, then serve it with official `axum::serve` and
  `with_graceful_shutdown` on Tauri's global Tokio runtime.
- Poll `GET /up` for readiness before opening the Tauri window.
- Load the local Laravel URL in a Tauri 2.13.1 window with
  `WebviewUrl::External`, restrict navigation to the exact loopback origin, and
  deny new windows.
- Fetch JSON from the Laravel server inside the WebView, update the title/DOM,
  and prove that remote-page IPC calls are denied.
- Gracefully drain an in-flight request during shutdown after `App::run_return`
  returns.
- A shutdown timeout aborts the server task; if termination still cannot be
  confirmed within the cancellation deadline, shutdown returns the still-owned
  `ServerHandle` explicitly so callers cannot silently detach it.

Out of scope: notifications, tray, updater, SQLite, packaging/bundling, mobile,
database/session persistence, POS/inventory features, and a reusable crate API.

## Commands

```sh
# Focused lifecycle/security tests (13 tests)
cargo test --manifest-path poc/Cargo.toml

# Headless WebView smoke test; reports fetch/title/CSP/IPC evidence and exits.
LARAVEL_RUST_POC_SMOKE=1 xvfb-run -a cargo run --manifest-path poc/Cargo.toml

# Interactive window
cargo run --manifest-path poc/Cargo.toml
```

## Runtime and security model

- **Single runtime:** no `#[tokio::main]`. Startup and final shutdown use
  `tauri::async_runtime::block_on`; the server task uses
  `tauri::async_runtime::spawn`. Tauri owns the global multi-thread Tokio
  runtime.
- **Logging:** `Application::init_logging()` is called through the public Laravel
  Rust API and the returned `LogGuard` is retained for the entire backend
  lifetime. It is dropped only after confirmation that the server task
  terminated. If a tracing subscriber is already installed in the process (for
  example by a test harness), `init_logging` reports `AlreadyInstalled` and the
  server degrades gracefully by logging to the existing subscriber instead of
  failing startup.
- **Shutdown:** `App::run_return` lets `main` await `ServerHandle::shutdown()`
  after the event loop exits. Shutdown consumes the handle and has two phases,
  each bounded by a per-phase deadline (`SHUTDOWN_TIMEOUT = 5s`): a
  graceful-shutdown await, and — on timeout — a forced cancellation await. The
  worst-case total is `2 * SHUTDOWN_TIMEOUT` (about 10s). `Application::run()` /
  `Application::serve()` are not used because `serve` binds internally and only
  reacts to OS signals. If both phases time out, shutdown returns
  `ShutdownError::Unconfirmed { server, .. }` with the still-owned
  `ServerHandle` (retaining both the task handle and logging guard). Callers
  must retain or retry that handle; dropping it would detach the potentially
  running task. A task stuck in non-yielding synchronous work cannot be forced
  to terminate, so the POC's `main` retains an unconfirmed handle (using
  `process::exit`, which terminates all tasks without dropping the handle) as
  its final cutoff. Retrying shutdown on an unconfirmed handle is safe.
- **Network:** HTTP only on `127.0.0.1`, ephemeral port, no fixed port or
  reusable credentials. A fresh `APP_KEY` is generated per application instance
  and the POC environment is isolated from ambient variables/`.env` files.
- **WebView:** Tauri starts with no capability files, no permissions, no custom
  commands/plugins, and `withGlobalTauri: false`. Only the exact
  `http://127.0.0.1:<port>` origin is navigable; `on_new_window` returns
  `NewWindowResponse::Deny`, and URL credentials are rejected.
- **HTTP headers:** the HTML response sets a self-only CSP, `no-store`, and the
  production `TrustHosts` check rejects forged `Host` headers with `400`.

### Unresolved risks

- Loopback HTTP is reachable by other local processes; POC routes have no
  authentication, CSRF protection, or TLS. `/__poc__/report` exists only for
  smoke evidence and must not ship in a real API.
- WebView authentication (cookies/session storage, login redirects, token
  handling) and origin hardening for privileged local APIs are not solved.
  WebView cookies are separate from system-browser cookies and loopback origin
  trust needs a deliberate design.
- The smoke evidence shows Tauri injects `__TAURI_INTERNALS__` into the remote
  page, but ACL rejects commands without an explicit remote capability. Keep it
  that way; never add a `remote` capability for this origin unless required and
  narrowly scoped.
- Tauri 2 `run_return` is desktop-oriented (iOS falls back to `run`); mobile
  lifecycle support would need a different design.

## Independent server lifecycle — limitations

This POC's independent Axum server lifecycle does **not** provide Laravel Rust
native server lifecycle parity, and it is **not** yet the production package API.
The following responsibilities are **unsupported** in this independent approach
because they live in Laravel Rust 0.6.0's private server internals
(`connections::serve`, `serve_on`, `Shutdown`, `Ticking`, `close_database`) and
are not reachable through public APIs:

- **Connection limits** (`max_connections`) — `into_router()` docs state a
  self-served router has neither the connection limit nor the idle timeout.
- **Idle timeout** (`header_read_timeout`) — configured inside private
  `connections::serve`.
- **Request-body timeout / `408`** — `TimedBody` is private.
- **Forced shutdown timeout / cutoff** — `shutdown_timeout`, `cut_off()`, the
  grace/`CLOSING` window, and `Shutdown` are private; no public API lets the
  package enforce a forced cutoff.
- **Background-task coordination** — `Shutdown::background()`/`committed()`/
  `background_finished()` are `pub(crate)`.
- **Laravel ticks and shutdown ticks** — `ticks::start()` and `Ticking::finish()`
  are `pub(crate)`, and `host()` stays `None`, so `Host::Server` behavior never
  activates.
- **Database pool shutdown** — `DatabaseManager` is only reachable via the
  private `services.built::<DatabaseManager>()` path.

The independent server only drains in-flight HTTP connections (via Axum's
`with_graceful_shutdown`); it does not wait for background work, shutdown ticks,
or database close on shutdown.

### Loopback binding does not authenticate local processes

Loopback-only binding (`127.0.0.1`) means only local processes can reach the
server — it does **not** mean only the WebView can. Any local user/process on
the same machine can connect to the ephemeral loopback port. The POC's routes
have no authentication, CSRF protection, or TLS. Loopback binding is necessary
but not sufficient for caller authentication; application-level auth on any
mutating route must be added by the application.

## Laravel Rust server limitation

`laravel-rust` 0.6.0 has no public API for serving a pre-bound listener with a
custom shutdown future: `Application::serve` binds internally and hardcodes the
OS shutdown signal, while `serve_on`/`begin_shutdown` are private. The documented
`into_router()` escape hatch is used here, but it bypasses Laravel's connection
limit, idle/body timeouts, tick startup, shutdown ticks/background-work drain,
and database shutdown. Recommended framework API: a public
`serve_with_shutdown(listener, shutdown_future)` (or equivalent custom listener
plus graceful shutdown) so desktop hosts can retain all server lifecycle
behavior.

## Cross-platform status

Verified on Linux x86_64 with WebKitGTK 2.54.3, GTK 3, libsoup 3, Rust 1.100.1,
under Xvfb. Windows (WebView2), macOS (WKWebView), Wayland, and mobile were not
tested. Linux requires the Tauri/WebKitGTK system development libraries; desktop
builds also need platform webview dependencies and an app icon because Tauri
codegen embeds one on desktop.
