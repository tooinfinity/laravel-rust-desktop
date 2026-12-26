# Laravel Rust + Tauri 2 feasibility POC

Isolated proof of concept for serving a Laravel Rust application from a Tauri 2
desktop shell over loopback HTTP. This is experimental evidence, not the final
`laravel-rust-desktop` public API.

## Scope

Proven:

- Bind an ephemeral loopback port (`127.0.0.1:0`) before configuring Laravel so
  `APP_URL` contains the reserved dynamic port.
- Boot `laravel-rust` 0.6.0 with `Application::try_create()`, `boot().await`, and
  `into_router()`, then serve it with official `axum::serve` and
  `with_graceful_shutdown` on Tauri's global Tokio runtime.
- Poll `GET /up` for readiness before opening the Tauri window.
- Load the local Laravel URL in a Tauri 2.13.1 window with
  `WebviewUrl::External`, restrict navigation to the exact loopback origin, and
  deny new windows.
- Fetch JSON from the Laravel server inside the WebView, update the title/DOM,
  and prove that remote-page IPC calls are denied.
- Gracefully drain an in-flight request during shutdown after `App::run_return`
  returns.

Out of scope: notifications, tray, updater, SQLite, packaging/bundling, mobile,
database/session persistence, POS/inventory features, and a reusable crate API.

## Commands

```sh
# Focused lifecycle/security tests (8 tests)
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
- **Shutdown:** `App::run_return` lets `main` await `ServerHandle::shutdown()`
  (5 second timeout) after the event loop exits. `Application::run()` /
  `Application::serve()` are not used because `serve` binds internally and only
  reacts to OS signals.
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
