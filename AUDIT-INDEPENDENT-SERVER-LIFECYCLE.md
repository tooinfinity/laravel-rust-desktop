# Audit: Independent Server Lifecycle

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `main` (POC); task branch `research/independent-server-lifecycle` does not exist yet
**Framework audited:** Laravel Rust `0.6.0` (cached registry source)
**POC:** `poc/` — `server.rs`, `app.rs`, `navigation.rs`, `main.rs`, `lib.rs`
**Constraints:** Audit only. No implementation changes, no fork, no upstream proposal, no new deps,
no production crate implementation. Existing POC uncommitted changes preserved (tree was clean).

---

## Executive summary

The POC's current approach — `Application::into_router()` served by `laravel::axum::serve()` (which is `axum::serve`) — works as a **smoke-level feasibility demonstration** (all 8 POC tests pass). It does **not** provide lifecycle parity with Laravel Rust's native `serve` command.

| # | Responsibility | Classification | Why (one line) |
|---|----------------|----------------|----------------|
| 1 | Listener binding + dynamic port | **Available** | `BoundLoopback::bind()` binds `127.0.0.1:0` before boot; port reserved for `APP_URL`. |
| 2 | Laravel app construction + boot | **Available** | `try_create()` + `boot()` are public; router built after boot. |
| 3 | HTTP connection limits | **Unavailable** | `into_router()` docs: router has "neither the connection limit nor the idle timeout." `LimitedListener` + `Semaphore` are `pub(super)`, not public. |
| 4 | TCP_NODELAY | **Implementable** | One line `set_nodelay(true)` per accepted stream; safe inside the package. |
| 5 | Idle timeout | **Unavailable** | `header_read_timeout` on hyper's `http1::Builder` is wired inside `connections::serve`; not exposed through `into_router()`. |
| 6 | Request-body timeout | **Unavailable** | `TimedBody` + `408` response is inside `connections::serve`; not exposed publicly. |
| 7 | Hyper connection behavior / streaming / upgrades | **Partial** | Can call `builder.serve_connection(...).with_upgrades()` directly, but must re-implement shutdown drain + upgrade permit release; `Connection` permit type is private. |
| 8 | Readiness detection | **Implementable** | `wait_for_ready` polls `GET /up` over raw TCP; public `Application::routes()` / health path available. |
| 9 | Graceful connection draining | **Partial** | Axum's `with_graceful_shutdown` stops accepting + lets in-flight finish, but the POC shutdown does not await `background_finished()`, ticks finish, or DB close — those are inside native `serve_on`/`finish`. |
| 10 | Shutdown timeout + forced cutoff | **Unavailable** | `shutdown_timeout`, `cut_off()`, `CLOSING` window, and DB-shutdown deadline live in native `serve_on`/`finish`; `Shutdown` type is `pub(crate)`. |
| 11 | Background-task tracking + shutdown | **Unavailable** | `Shutdown::background()`/`committed()`/`background_finished()` are `pub(crate)`; no public hook to register/layer background work. |
| 12 | Laravel ticks + shutdown ticks | **Unavailable** | `ticks::start()` and `Ticking::finish()` are `pub(crate)`; ticks never start under an independent server (host is `None`). |
| 13 | Database pool shutdown | **Unavailable** | `DatabaseManager::shutdown()` exists but is only reachable via `shared.services.built::<DatabaseManager>()` (private path); `close_database()` is private. |
| 14 | Logging init + `LogGuard` ownership | **Available** | `Application::init_logging()` returns public `LogGuard`; package can hold it for process lifetime. |
| 15 | Request instrumentation + tracing | **Partial** | `into_router()` includes `KernelLayer` + request span tracing + `RequestId`; but no `host()` (`Host::Server` never set), so request classification/behavior that checks `host()` differs. |
| 16 | Tauri runtime ownership + exit coordination | **Implementable** | Tauri's async runtime + `app.run_return()` + `block_on(server.shutdown())` is exactly what the POC does; fully controllable by the package. |

**Bottom line:** Neither Approach A (Axum server) nor Approach B (raw Hyper) can reproduce Laravel Rust's native server lifecycle using only Laravel Rust 0.6.0 public APIs. The independent approach is **Implementable for a minimal, loopback-only desktop backend** but is **Partial/Unavailable** for every production-grade lifecycle responsibility (3, 5, 6, 9, 10, 11, 12, 13).

---

## 1. Lifecycle capability matrix

Source references are to the cached Laravel Rust 0.6.0 source at
`~/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/laravel-rust-0.6.0/` unless noted.

### 1. Listener binding and dynamic port allocation — **Available**

**POC:** `poc/src/server.rs:62-94` — `BoundLoopback::bind()` binds `StdTcpListener` on `127.0.0.1:0`, sets non-blocking, reads the assigned port, and builds `APP_URL`/`origin` from it *before* Laravel configures. A second bind to the same port fails with `AddrInUse` (test `binds_ephemeral_loopback_port_and_reports_conflicts_and_non_loopback`, lines 382-393).

**Laravel Rust native:** `src/foundation/console.rs:206` binds `tokio::net::TcpListener` inside `serve_on`; `src/foundation/connections.rs:28-43` `LimitedListener` wraps it. `Server` config defaults host `127.0.0.1`, port `8000` (`src/config/server.rs:15-43`).

**Classification:** Available. The package can bind the listener itself (as the POC does) and pass it into the router's server. No framework change needed.

### 2. Laravel application construction and boot — **Available**

**POC:** `poc/src/server.rs:174-181` — `try_create()`, then `boot().await`, then `into_router()`.

**Laravel Rust native:** `ApplicationBuilder::try_create()` (`src/foundation/mod.rs:1034`), `Application::boot()` (`src/foundation/mod.rs:150`), `Application::into_router()` (`src/foundation/mod.rs:340`). `into_router()` doc (line 339): *"Call [`boot`](Self::boot) before serving the router."*

**Classification:** Available. Public and sufficient.

### 3. HTTP connection limits — **Unavailable**

**Laravel Rust native:** `Server.max_connections` default `8192` (`src/config/server.rs:33`). `serve_on` (`src/foundation/console.rs:222,234`) wraps the listener in `LimitedListener::new(listener, max_connections)`. `LimitedListener` (`src/foundation/connections.rs:28-69`) is `pub(super)`; its `Semaphore` gate makes connections past the limit wait in the OS accept queue. It is **not** exported publicly.

**into_router() doc** (`src/foundation/mod.rs:339`): *"A router you serve yourself has neither the connection limit nor the idle timeout."*

**Classification:** Unavailable. There is no public API to apply `max_connections` to a self-served router. Re-implementing a semaphore-gated listener is possible but would be a duplicate, unsupported transport — and `LimitedListener`'s permit-release-on-drop semantics (including after upgrades) are internal.

### 4. TCP_NODELAY — **Implementable**

**Laravel Rust native:** `LimitedListener::accept` calls `stream.set_nodelay(true)` (`src/foundation/connections.rs:55`), tested at `accepted_connections_have_nodelay_set` (lines 266-275).

**Independent:** The package accepts raw `TcpStream`s and can call `set_nodelay(true)` on each. Safe, self-contained, no framework dependency.

**Classification:** Implementable.

### 5. Idle timeout — **Unavailable**

**Laravel Rust native:** `Server.idle_timeout` default 75s (`src/config/server.rs:39`). `connections::serve` (`src/foundation/connections.rs:71-140`) configures hyper's `http1::Builder` with `header_read_timeout(idle)` via `TokioTimer` (lines 83-87); `header_read_timeout(None)` when idle is zero. The builder is per-connection (`builder.clone()` at line 117).

**into_router() doc:** idle timeout not applied to self-served routers.

**Classification:** Unavailable. `http1::Builder` configuration is internal to `connections::serve`. The package could set its own hyper-level read deadline, but that would duplicate hyper-util internals and diverge from framework behavior.

### 6. Request-body timeout — **Unavailable**

**Laravel Rust native:** `Server.body_timeout` default 60s (`src/config/server.rs:43`). `connections::serve` wraps the request body in `TimedBody` (`src/foundation/connections.rs:111-115, 142-220`), which fails with `BodyTimedOut` → HTTP `408` after `PROGRESS = 16 KiB` stalls (`src/foundation/connections.rs:152, 208`).

**Classification:** Unavailable. `TimedBody` and the `408` mapping are private. Re-implementing a timed body is possible but would not produce the framework's exact `408`/error-handling path.

### 7. Hyper connection behavior, streaming and upgrades — **Partial**

**Laravel Rust native:** `connections::serve` drives each connection with
`builder.serve_connection(TokioIo::new(io), service).with_upgrades()` (`src/foundation/connections.rs:122`), racing completion against a shutdown signal that calls `connection.graceful_shutdown()` (lines 121-133). The `Connection` wrapper holds the semaphore permit until hyper drops it, including after upgrades/streaming (`Connection` docs, lines 222-227).

**Independent:** The package *can* call `http1::Builder::serve_connection(...).with_upgrades()` directly on accepted streams — that is public hyper-util API. However:
- It cannot reuse `LimitedListener`'s permit bookkeeping (private).
- It cannot hook the framework's per-connection shutdown signal (`signal_tx`/`close_rx` watch channels, private).
- Upgrade/drain semantics must be re-derived.

**Classification:** Partial. Mechanically possible with hyper-util directly, but not with framework parity, and it duplicates Laravel Rust's transport stack (hyper 1.6 + hyper-util 0.1.5 are already Laravel Rust dependencies).

### 8. Readiness detection — **Implementable**

**POC:** `poc/src/server.rs:209-233` `wait_for_ready` polls `GET /up` over raw TCP until status 200 or timeout. Tests `readiness_times_out_when_the_server_never_answers` (lines 466-488) and `starts_serves_http_routes_and_shuts_down_gracefully` (lines 396-463) prove it.

**Laravel Rust native:** Health path is `routing.health` (default `/up`), compiled into the router (`src/foundation/mod.rs:258, 1258`). Kernel fast-path returns `HEALTHY` without a span for health checks (`src/foundation/kernel.rs:397-403`).

**Classification:** Implementable. The package polls `GET <origin>/up`. No framework API needed beyond the public health route.

### 9. Graceful connection draining — **Partial**

**POC:** `poc/src/server.rs:129-145` `ServerHandle::shutdown()` sends a oneshot and awaits the server task with a 5s timeout. Test `graceful_shutdown_drains_an_in_flight_request` (lines 490-527) proves an in-flight `/api/slow` (300ms) completes before shutdown returns.

**Laravel Rust native:** `serve_on` (`src/foundation/console.rs:237-241`) begins shutdown (`shared.shutdown.begin()`), which closes the accept `watch` channel so `connections::serve` stops accepting; in-flight connections drain via `graceful_shutdown()`. After the server future resolves, `background_finished()` and `Ticking::finish()` run, then `close_database()` (`src/foundation/console.rs:256-261, 281-295`).

**Gap:** The POC's `shutdown()` does **not** invoke background-task finish, ticks finish, or database close — those are private (`Shutdown`, `Ticking`, `close_database`). So draining is partial: in-flight HTTP requests drain, but framework background work does not.

**Classification:** Partial for HTTP connections; Unavailable for full framework drain.

### 10. Shutdown timeout and forced cutoff — **Unavailable**

**Laravel Rust native:** `Server.shutdown_timeout` default 20s (`src/config/server.rs:27`). `serve_on` (`src/foundation/console.rs:243-276`) waits for `stopped`, sleeps `grace`, then on deadline calls `shared.shutdown.cut_off()`, joins connections/background/DB with a 1s `CLOSING` window (`CLOSING = 1s`, line 352). `finish()` (`src/foundation/console.rs:297-337`) repeats this for console commands with `background_finished()`, ticks `finish()`, and `close_database` deadline.

`Shutdown` (`pub(crate)`, `src/foundation/mod.rs:41`) is `laravel_core::foundation::shutdown::Shutdown` — `begin()`, `cut_off()`, `is_stopping()`, `is_cut_off()`, `background_finished()`, `begun()`, `cutting_off()` (`laravel-rust-core-0.6.0/src/foundation/shutdown.rs`).

**Classification:** Unavailable. `Shutdown`, `cut_off()`, the grace window, and `CLOSING` are all private. No public API lets the package enforce a forced cutoff.

### 11. Background-task tracking and shutdown — **Unavailable**

**Laravel Rust native:** `task::background()` admits work tracked by `Shutdown.background` (`BackgroundWork.active` + `finished` Notify); shutdown waits via `background_finished()` (`shutdown.rs:51-82`). `Shutdown::background()`/`committed()` are `pub(crate)`.

**Classification:** Unavailable. No public API to register background work for the server's shutdown to wait on.

### 12. Laravel ticks and shutdown ticks — **Unavailable**

**Laravel Rust native:** `ticks::start(context, Host::Server)` (`laravel-rust-core-0.6.0/src/task/ticks.rs:339`) sets `app.host = Host::Server` and spawns tick loops keyed on `app.shutdown.begun()` / `cutting_off()`. `Ticking::finish(app)` runs `run_on_shutdown` ticks (`ticks.rs:317-324`). `start()`/`Ticking`/`Running` are `pub(crate)`. `Application::host()` returns `None` until a server/worker/command sets it (`src/foundation/mod.rs:263-265`).

**Gap:** Under an independent server, `host()` is `None`, ticks never start, and shutdown ticks never run. The package cannot call `ticks::start()` (private) and cannot set `Host::Server` (it is set inside `serve_on`).

**Classification:** Unavailable.

### 13. Database pool shutdown — **Unavailable**

**Laravel Rust native:** `close_database(shared)` (`src/foundation/console.rs:281-295`) builds `DatabaseManager` via `shared.services.built::<DatabaseManager>()` (private) and calls `manager.shutdown()` (`laravel-rust-database-0.6.0/src/db.rs:473-475`).

**Gap:** `services.built::<DatabaseManager>()` is `pub(crate)`; the package cannot reach the manager from an `Application` value. `DatabaseManager::shutdown()` itself is public, but undiscoverable without the private container path.

**Classification:** Unavailable. (And note: if the desktop app never enables the `database` feature or never opens a pool, this responsibility is vacuous — see constraints below.)

### 14. Logging initialization and `LogGuard` ownership — **Available**

**POC:** `poc/src/app.rs` sets `LOG_CHANNEL = "stderr"`, `LOG_LEVEL = "warn"` (lines 116-117) but does **not** call `init_logging()` — it relies on Laravel Rust's default subscriber behavior under tests.

**Laravel Rust native:** `Application::init_logging()` (`src/foundation/logging.rs:188-229`) returns `LogGuard` (public, `#[must_use]`). `LogGuard` holds `WorkerGuard`s (non-blocking writers) and, with `opentelemetry`, the tracer provider; `Drop` flushes writers and exports spans (`logging.rs:132-148`). `Application::run` installs it before the Tokio runtime starts; the guard must be held for the process lifetime.

**Classification:** Available. The package can call `application.init_logging()` after `try_create()` and hold the returned `LogGuard` until shutdown. One caveat: `set_global_default` fails with `AlreadyInstalled` if a subscriber is already present (e.g. a test harness).

### 15. Request instrumentation and tracing — **Partial**

**Laravel Rust native:** `Kernel::wrap()` (`src/foundation/kernel.rs:38-57) layers `KernelLayer`, `ResponseBoundary`, `DisableDefaultBodyLimitLayer`, `BootLayer`, and global middleware into the router. `KernelService::call` (`src/foundation/kernel.rs:385-433`) creates a request span at `REQUEST_TARGET = "laravel::request"` (`laravel-rust-core-0.6.0/src/foundation/telemetry.rs:248`), assigns `RequestId`, records method/path/route, and tags JSON log lines with request context. `log::LogBridge` forwards `log`-crate records (e.g. sqlx) into tracing (`logging.rs:270-285`).

**into_router()**: The returned router **includes** these kernel layers (they're baked into `self.router` at build time, `src/foundation/mod.rs:274-282, 1274-1282`). So request tracing, `RequestId`, health fast-path, and body-limit disabling all survive `into_router()`.

**Gap:** `Application::host()` returns `None` under an independent server (no `Host::Server`), so any behavior that branches on `host().is_server()` differs. Also, `LogGuard`/subscriber installation is separate from the router (see #14).

**Classification:** Partial. Request tracing works out of the router, but the "server" host context is absent.

### 16. Tauri runtime ownership and application exit coordination — **Implementable**

**POC:** `poc/src/main.rs` — binds server before `tauri::Builder`, runs `start_server` + `wait_for_ready` on `tauri::async_runtime::block_on`, builds Tauri with `.setup(...)`, runs `app.run_return(...)`, then `block_on(server.shutdown())` (lines 29-111). Smoke mode exits via `app_handle.exit(0)`/`exit(3)` (lines 82-89).

**Classification:** Implementable. The package fully controls Tauri runtime ownership and exit coordination; nothing in Laravel Rust restricts this.

---

## 2. Axum versus Hyper comparison

Both approaches start from `Application::into_router()` (an `axum::Router`) and an independently bound `tokio::net::TcpListener`.

| Concern | Approach A — Axum server (`axum::serve`) | Approach B — Raw Hyper (`http1::Builder::serve_connection`) |
|---|---|---|
| Connection limits (`max_connections`) | ✗ Not available (private `LimitedListener`) | ✗ Not available |
| TCP_NODELAY | ✗ Not applied by `axum::serve` | ✅ Implementable per stream |
| Idle timeout (`header_read_timeout`) | ✗ Not applied | ✅ Available via hyper-util `http1::Builder` |
| Request-body timeout (`TimedBody`/`408`) | ✗ Not applied | ✅ Implementable but must re-derive `408` |
| HTTP/1 only | ✅ (`axum::serve` is HTTP/1) | ✅ (`http1::Builder`) |
| Upgrades (`with_upgrades`) | ✅ (axum handles internally) | ✅ (hyper-util `.with_upgrades()`) |
| Graceful shutdown (`with_graceful_shutdown`) | ✅ Stops accepting + drains in-flight | ⚠️ Must wire watch signal + `graceful_shutdown()` manually |
| Forced cutoff / shutdown timeout | ✗ Not available | ✗ Not available |
| Background-task / ticks / DB shutdown | ✗ All private | ✗ All private |
| Reuses Laravel Rust transport stack | ✅ Same hyper/axum versions as framework | ⚠️ Duplicates hyper-util usage the framework already owns |
| Code volume / complexity | Low | High (manual connection loop) |

### Meaningful advantage?

**No.** Approach B buys direct control over `http1::Builder` (idle `header_read_timeout`, `TCP_NODELAY`, body timeout) but at the cost of re-implementing the entire connection loop, shutdown drain, upgrade permit release, and `408` body-timeout mapping — none of which can draw on Laravel Rust's private `connections::serve`. Approach A gives the same HTTP semantics with far less code and no dependency duplication, at the cost of idle/body timeouts and connection limits.

Since neither approach can supply responsibilities 3, 5, 6, 9 (full), 10, 11, 12, or 13 from public APIs, **the choice of transport does not change the audit outcome.** Approach A is the simpler starting point; Approach B adds complexity without closing any capability gap.

### Dependency duplication / compatibility

Laravel Rust 0.6.0 depends on `axum 0.8`, `hyper 1.6` (http1, server), `hyper-util 0.1.5` (tokio, service), `tokio`, `tower` (`Cargo.toml:285-361`). The POC's `Cargo.toml` pins `laravel-rust = "=0.6.0"` with `default-features = false` and does not directly depend on axum/hyper/tokio beyond what's needed. Adding an independent server would pull in `axum`/`hyper`/`hyper-util`/`tokio` directly — versions must stay compatible with Laravel Rust's locked versions to avoid duplicate runtime copies (double `tokio` runtimes, duplicated `tower` service layers). This is manageable but adds surface area for version drift.

---

## 3. Security assessment

The POC is explicitly designed as **loopback-only**, and this is the correct security posture for a local desktop backend.

### 3.1 Loopback-only binding — ✅ Enforced

`BoundLoopback::bind_on()` (`poc/src/server.rs:70-78`) rejects any address whose IP is not `127.0.0.1` (`InvalidInput`). `bind()` uses `127.0.0.1:0`. Tests confirm non-loopback and port-conflict rejection (lines 382-393).

**Residual risk:** A dynamic ephemeral port is still a *listening TCP socket on the loopback interface*. Any local user/process on the same machine can connect to it. Loopback-only does **not** mean "only the WebView can reach it" — it means "only local processes can reach it." This is inherent to any local HTTP desktop server and must be accepted (or mitigated by authentication, #3.2).

### 3.2 Local HTTP request authentication — ⚠️ Partial / application-defined

The POC's `api_poc` route (`poc/src/app.rs:158-165`) returns JSON with no authentication. The forged-host test (`poc/src/server.rs:432-435`) shows Laravel's `TrustProxies`/routing rejects a forged `Host` header with 400, but that is request-validation, not caller authentication.

There is **no public Laravel Rust API** for "only this WebView may call these routes." Authentication (session, token, API key) must be implemented by the application's routes, independent of the server. The package itself cannot enforce caller identity at the transport layer without a local socket / Unix domain socket (not supported by Laravel Rust's TCP server) or a shared secret.

### 3.3 WebView-origin validation — ✅ Enforced in POC

`is_allowed_navigation()` (`poc/src/navigation.rs:10-24`) allows only the exact loopback HTTP origin (scheme `http`, host `127.0.0.1`, same port, no credentials). Denies other ports, `localhost`, HTTPS, subdomain lookalikes (`127.0.0.1.evil.example`), userinfo, `file:`, `tauri:`, `about:blank`. Test at lines 32-61. `on_new_window` denies all popups (`main.rs:62`).

**Note:** This is **WebView navigation security**, distinct from HTTP API authentication (#3.2). A navigated page is same-origin to the server, but that does not authenticate arbitrary local processes to the HTTP API.

### 3.4 CSRF considerations — ⚠️ Application-dependent

Laravel Rust CSRF protection (if any) is route/middleware configured by the application. The POC has no session (`SESSION_DRIVER = "memory"`, `poc/src/app.rs:114`) and no CSRF middleware shown. For a desktop backend, same-origin WebView requests are the expected clients; CSRF tokens are optional unless the WebView loads third-party content (which navigation validation, #3.3, prevents).

### 3.5 Tauri IPC restrictions — ✅ Demonstrated

The smoke test asserts `window.__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows")` is **denied** (`main.rs:122-129`, `poc/src/app.rs:62-87`). This confirms the default Tauri capability/allowlist blocks unbound IPC. The package should keep Tauri IPC allowlisted to specific commands only.

### 3.6 Remote navigation restrictions — ✅ Enforced in POC

`is_allowed_navigation` rejects HTTPS, other hosts, other ports, non-HTTP schemes. WebView opens only the loopback origin (`WebviewUrl::External(entry_url)`, `main.rs:58`).

### 3.7 Port exposure and local-process access — ⚠️ Inherent risk

The ephemeral loopback port is discoverable by any local process (e.g. by scanning `127.0.0.1`). Combined with #3.2 (no transport-level caller auth), a malicious local process could send HTTP requests to the Laravel backend. Mitigations available to the package/application:
- Bind and immediately record the port; keep it short-lived.
- Application-level authentication on mutating routes.
- Optionally bind to a Unix-domain socket if Laravel Rust ever supports it (it does not in 0.6.0 — `Server.host` is TCP only, `src/config/server.rs:18-23`).

### Distinction: WebView navigation security vs HTTP API authentication

These are orthogonal:
- **Navigation security** (#3.3) controls what the WebView may load → prevents the WebView from rendering remote/untrusted content. ✅ Solved in the POC.
- **HTTP API authentication** (#3.2) controls which *local processes* may call the backend → not solved by loopback binding or navigation validation. ⚠️ Requires application-level auth or acceptance of local-process access.

---

## 4. Concrete limitations of the independent approach

The following **cannot** be satisfied using Laravel Rust 0.6.0 public APIs without framework changes:

1. **No connection limit** (`max_connections`) on a self-served router. `into_router()` docs state a self-served router has neither the connection limit nor the idle timeout. `LimitedListener` is `pub(super)`.
2. **No idle timeout** on a self-served router. `header_read_timeout` is configured inside private `connections::serve`.
3. **No request-body timeout / `408`.** `TimedBody` is private.
4. **No forced shutdown timeout / cutoff.** `shutdown_timeout`, `cut_off()`, `CLOSING`, and `Shutdown` are private; `Shutdown` is not exported.
5. **No background-task tracking.** `Shutdown::background()`/`committed()`/`background_finished()` are `pub(crate)`.
6. **No ticks / shutdown ticks.** `ticks::start()` and `Ticking::finish()` are `pub(crate)`; `host()` stays `None`, so `Host::Server` behavior never activates.
7. **No database pool shutdown.** `DatabaseManager` is only reachable via `shared.services.built::<DatabaseManager>()` (`pub(crate)`).
8. **No `Host::Server` context.** Any route/middleware branching on `foundation::host()` or `Application::host()` sees `None`.

Behavior that **cannot match** Laravel Rust's native server (explicit, not claimed):
- Idle `header_read_timeout` and per-connection `TCP_NODELAY` + semaphore limits come together in `LimitedListener`/`connections::serve`; an independent server gets NONE of them by default.
- Graceful shutdown in the native server waits for HTTP drain **then** background work, shutdown ticks, and DB close with a grace + forced-cutoff window. The independent server only gets HTTP drain (Axum `with_graceful_shutdown`) unless it re-implements the rest.
- Body timeout yields `408` via `TimedBody`; an independent server has no equivalent.

---

## 5. Minimum viable production architecture

Given the constraints (no fork, no framework changes, public APIs only), the smallest defensible design is:

1. **Bind loopback** `127.0.0.1:0` before `try_create()` (as the POC does), reserve the port, derive `APP_URL`.
2. **`try_create()` → `boot()` → `init_logging()` → hold `LogGuard`** for process lifetime.
3. **`into_router()`** → serve with **Approach A** (`axum::serve` / `laravel::axum::serve`) + `with_graceful_shutdown` on a Tauri-owned oneshot.
4. **Readiness** via `GET /up` polling (as the POC).
5. **Tauri runtime** owns the event loop; on exit, `block_on(server.shutdown())` then `app.run_return()`.
6. **Navigation** restricted to the exact loopback origin (as the POC); `on_new_window` deny.
7. **Application-level auth** on any mutating route (accept that local processes can reach the loopback port).
8. **No database, no ticks, no background tasks** in the MVP — or gate those features behind an explicit opt-in with the caveat that shutdown won't wait for them.

**Accepted gaps in the MVP:** no connection limit, no idle timeout, no body timeout, no forced shutdown cutoff, no background/tick/DB shutdown coordination. These must be documented as known limitations, not hidden.

---

## 6. Features that should be deferred

Defer until Laravel Rust exposes public server-lifecycle APIs (or until a fork/framework change is permitted):

- Connection limits (`max_connections`) — #3 Unavailable.
- Idle timeout — #5 Unavailable.
- Request-body timeout / `408` — #6 Unavailable.
- Forced shutdown timeout + cutoff — #10 Unavailable.
- Background-task tracking — #11 Unavailable.
- Ticks + shutdown ticks — #12 Unavailable (also requires `Host::Server`).
- Database pool shutdown — #13 Unavailable (vacuous if `database` feature unused).
- Any behavior keyed on `host() == Host::Server`.

Also defer: raw-Hyper Approach B (adds complexity without closing any gap), and any remote/non-loopback binding.

---

## 7. Recommendation

### **Simplify scope — proceed with a deliberately limited, loopback-only backend.**

Do **not** attempt to reproduce Laravel Rust's native server lifecycle. It cannot be done with Laravel Rust 0.6.0 public APIs. Instead:

- **Proceed** with Approach A (`into_router()` + `axum::serve`), loopback-only, ephemeral port, `/up` readiness, Axum graceful shutdown, Tauri-owned runtime, navigation-origin validation, application-level auth on mutating routes.
- **Document explicitly** that the independent server lacks: connection limits, idle timeout, body timeout, forced shutdown cutoff, background-task/tick/DB shutdown coordination, and `Host::Server` context.
- **Scope the package** to "local desktop backend served from the WebView's loopback origin," not "a general-purpose Laravel Rust server replacement."
- **Revisit** if/when Laravel Rust exposes a public server-lifecycle surface (e.g. a public `serve(listener, router, config)` or `Shutdown`/`Ticking` handles).

**Do not** claim full lifecycle parity. The POC demonstrates smoke-level HTTP serve/shutdown only (8 tests pass); none of the production lifecycle responsibilities 3, 5, 6, 9(full), 10, 11, 12, 13 are available from public APIs.

---

## Source reference index

| File | Line(s) | Relevance |
|------|---------|-----------|
| `poc/src/server.rs` | 62-94, 129-145, 158-206, 209-233, 257-294, 382-462, 490-527 | POC server binding, start, shutdown, readiness, tests |
| `poc/src/app.rs` | 97-144, 116-117, 158-165, 167-171 | POC app config, boot, env, routes |
| `poc/src/navigation.rs` | 10-24, 32-61 | Navigation origin validation + tests |
| `poc/src/main.rs` | 29-111, 122-129 | Tauri runtime, exit coordination, smoke |
| `laravel-rust-0.6.0/src/foundation/mod.rs` | 111-118, 150-152, 263-265, 336-342, 380-382, 1034, 1216-1313 | `Application`, `boot`, `into_router` doc, `host()`, `Shutdown`, `assemble` |
| `laravel-rust-0.6.0/src/foundation/connections.rs` | 28-69, 71-140, 142-220, 222-227, 266-275 | `LimitedListener`, `serve`, `TimedBody`, `Connection`, nodelay test |
| `laravel-rust-0.6.0/src/foundation/console.rs` | 192-278, 281-295, 297-337, 352 | `serve_on`, `close_database`, `finish`, `CLOSING` |
| `laravel-rust-core-0.6.0/src/foundation/shutdown.rs` | 6-120 | `Shutdown`, `background()`, `cut_off()`, `background_finished()` |
| `laravel-rust-core-0.6.0/src/task/ticks.rs` | 313-355, 365-390, 392-397 | `Ticking`, `ticks::start`, `run_named` |
| `laravel-rust-database-0.6.0/src/db.rs` | 473-475 | `DatabaseManager::shutdown()` |
| `laravel-rust-core-0.6.0/src/config/server.rs` | 14-53 | `Server` config: host, port, shutdown_timeout, max_connections, idle_timeout, body_timeout |
| `laravel-rust-0.6.0/src/foundation/kernel.rs` | 38-57, 372-433, 445-455 | `Kernel::wrap`, `KernelService::call`, request span |
| `laravel-rust-core-0.6.0/src/foundation/telemetry.rs` | 248, 48-53 | `REQUEST_TARGET`, `end_now` |
| `laravel-rust-0.6.0/src/foundation/logging.rs` | 132-148, 188-229 | `LogGuard`, `init_logging()` |
| `laravel-rust-core-0.6.0/src/foundation/hosting.rs` | 24-38 | `Host::Server` |
| `laravel-rust-console-0.6.0/src/console/signals.rs` | 583-613 | `shutdown_signal()` (process-global Ctrl+C/SIGTERM) |
| `laravel-rust-0.6.0/Cargo.toml` | 285-361 | axum 0.8, hyper 1.6, hyper-util 0.1.5 versions |
