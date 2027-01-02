# Security model: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Target design proposal — this document itself contains no production code. See the current-release note below.

> **Implementation status (current release):** The current crate implements the server-core subset of this security model and the blocking `TauriServer` lifecycle facade, including bounded graceful shutdown (`ServerHandle::shutdown()`, `ShutdownError` with unconfirmed-handle retention), readiness polling (`wait_for_ready`), mandatory cleanup attempted on readiness failure inside `TauriServer::start` (with `TauriStartError::Readiness` preserving the cleanup result and any `Unconfirmed` handle), and `TauriServer::shutdown` returning `ShutdownError` unchanged. Dropping a live handle or facade requests task cancellation via `abort()` but cannot await or confirm termination. Cleanup after successful startup is application-driven and does not run automatically on Tauri restart, `run()`, signals, or abrupt exits. WebView/Tauri hardening (M4–M7), authentication/CSRF (M11, M14), and sanitized error/log output (M12) remain application-owned or deferred as noted below. The lifecycle facade does not secure local HTTP.

---

## 1. Purpose

This document defines the security model and threat boundaries for `laravel-rust-desktop` v0.1.0. It establishes what the design protects, what it assumes, what it explicitly does **not** protect, and what remains an unresolved decision.

The core premise: **laravel-rust-desktop serves a Laravel Rust application over loopback HTTP to a local Tauri WebView.** The threat model is therefore a **local-desktop** model: the TCP server is directly reachable only by processes on the same machine, and the WebView is the intended client. That does not exclude remote influence: an attacker-controlled website opened in the user's **regular browser** (not the WebView) can induce that browser to send requests to `127.0.0.1:<port>` — a **browser-mediated remote web attacker** (§4.2, §5.8).

---

## 2. Core security principles

1. **Loopback-only binding.** The HTTP server binds exclusively to `127.0.0.1` (never `0.0.0.0`, never a LAN address, never an IPv6 non-loopback address). The port is ephemeral (`:0`), assigned by the OS at bind time.
2. **Least-privilege WebView (application integration requirement).** The application creates the WebView and MUST restrict it to the exact loopback origin the server bound to. Remote navigation, HTTPS, other hosts, other ports, URL credentials, `file:`, `tauri:`, and `about:blank` MUST be denied, and new windows (popups) MUST be denied. The package API does not create the WebView or enforce these guards (`docs/architecture.md` §3.3, §9); omitting them leaves the WebView unprotected.
3. **Minimal Tauri IPC surface.** `withGlobalTauri: false`; no capability files; no permissions; no custom commands or plugins in v0.1.0. IPC is allowlisted to specific commands only; the default (proven in the POC) is that `__TAURI_INTERNALS__.invoke` calls are denied.
4. **No transport-layer authentication.** Loopback binding restricts **reachability** to local processes; it does **not** authenticate any caller. There is no TLS, no mTLS, no Unix-domain socket, and no shared secret at the transport layer in v0.1.0.
5. **Application-owned authentication.** Authentication (if any) on mutating HTTP endpoints is the application's responsibility, implemented at the route/middleware layer. The package provides no auth primitive in v0.1.0.
6. **Fail closed on startup.** If binding, booting, or `DesktopServer::start()` fails, the package returns an error and cleans up owned resources rather than exposing a partially-started server. `ServerHandle::shutdown()` provides bounded graceful shutdown (two-phase drain plus forced cancellation), and `ShutdownError::Unconfirmed` retains the still-owned handle when termination cannot be confirmed. Readiness polling (`wait_for_ready`) is distinct from listener binding. `TauriServer::start` combines start and readiness for synchronous Tauri lifecycle locations; if readiness fails, it attempts bounded shutdown and returns `TauriStartError::Readiness { error, cleanup }`, preserving any `Unconfirmed` handle in `cleanup`. Dropping a live handle or facade requests task cancellation via `abort()` as a safety fallback but cannot await or confirm termination; a package-created `LogGuard` remains with the server task until that task exits. When using the core directly, a readiness timeout leaves the server running with cleanup owned by the caller. On normal exit after `run_return()`, the application MUST call `TauriServer::shutdown()` or `ServerHandle::shutdown()` and handle `Ok`, `ShutdownError::Server`, and `ShutdownError::Unconfirmed` explicitly. See `docs/api-design.md` §1.1, §4.3, §4.4, and §4.6.
7. **One server start per process in v0.1.0.** After configuration validation, a process-wide one-shot gate rejects a second valid `DesktopServer::start()` attempt, including after startup failure, handle drop, or shutdown. Laravel Rust's tracing subscriber is process-global; independent per-server `LogGuard` lifetimes are not supported by this initial design. Separate desktop processes are independent.

---

## 3. Critical limitation: loopback ≠ authentication

> **Loopback-only binding (`127.0.0.1`) does not authenticate local processes.**

A dynamic ephemeral port is still a **listening TCP socket on the loopback interface**. Any local user or process on the same machine can connect to it (e.g. by scanning `127.0.0.1` or by discovering the port). Loopback binding means "only local processes can reach it" — it does **not** mean "only the WebView can reach it." It also does **not** prevent a remote website from inducing the user's regular browser (a local process) to send requests to the loopback listener (browser-mediated attack, §4.2 and §5.8).

This is inherent to any local HTTP desktop server and must be accepted, or mitigated by:

- Application-level authentication on mutating routes (not provided by the package in v0.1.0).
- Keeping the server short-lived (bind at startup, shut down on exit).
- Optionally, in the future, a Unix-domain socket if Laravel Rust ever supports non-TCP hosts (it does not in 0.6.0).

**This document does not invent a complete authentication mechanism.** The implementation has not established one. Authentication requirements are documented (§5.7, §6) as requirements and unresolved decisions, not as implemented behavior.

Likewise, **WebView navigation restrictions do not authenticate local processes to the HTTP API.** Navigation security controls what the WebView may load; API authentication controls which local processes may call the backend. These are orthogonal concerns (the POC makes this distinction explicitly). Both are application-owned in v0.1.0: the package API creates neither the WebView guards nor authentication/CSRF middleware.

---

## 4. Threat model

### 4.1 Assets and sensitive boundaries

| Asset | Sensitivity | Boundary |
|-------|-------------|----------|
| Laravel Rust application instance (routes, controllers, business logic) | High | Exposed via loopback HTTP to local processes only |
| `APP_KEY` / application encryption key | High | In-memory only; generated fresh per instance; never transmitted |
| Database connection settings / credentials (`DATABASE_URL`, `DB_WRITE_URL`, etc.) | High | In-memory via reviewed `database_env` allowlist; never logged or echoed in errors (M12); not persisted by package |
| Request/response payloads (potentially user data) | Medium | Loopback HTTP, no TLS; readable by any local process that connects |
| Server process / logging output | Medium | `LogGuard` writes to stderr; may contain request context |
| Tauri IPC surface | Medium | Application Tauri config: allowlisted commands only; default deny for unbound invocations (not package-enforced) |
| WebView rendering context | Medium | Application-created; loads only loopback origin and CSP restricts embedded content only when the application applies M4/M7 (not package-enforced) |

### 4.2 Potential attackers

| Attacker | Capability | Motivation |
|----------|------------|------------|
| **Local malicious process** (any user process on the same machine) | Can open TCP connections to `127.0.0.1:<ephemeral-port>`; can scan loopback ports | Read or mutate backend state; exfiltrate `APP_KEY`-derived data; issue unauthenticated mutating requests |
| **Local untrusted user** | Same as above, plus file-system access to logs/stderr | Read application logs; extract request context or secrets from stderr |
| **Compromised WebView / third-party script** (if navigation restriction is bypassed or third-party content is loaded) | Same-origin to the loopback origin once navigated there | Call the backend API from within the WebView; read responses |
| **Remote attacker (direct network)** | **None for direct connections** — the server binds to `127.0.0.1`; the attacker cannot open a TCP connection to it from another host | N/A (direct network access out of scope by design) |
| **Browser-mediated remote web attacker** (attacker-controlled web content opened in the user's regular browser, outside the Tauri WebView) | Cannot connect directly, but can cause the user's browser to issue cross-origin requests to `http://127.0.0.1:<port>` when browser policy, cookie attributes (`SameSite`, `Secure`), and port discovery permit it. Browser protections (CORS, Private Network Access, mixed-content rules) restrict what script can read or send, but simple/top-level requests can still reach the server. Responses are normally opaque to the attacker. | CSRF-style state changes, especially against cookie/session-authenticated mutating routes; abuse of ambient browser credentials; probing local endpoints |

### 4.3 Attack surfaces

| Surface | Description | v0.1.0 control |
|---------|-------------|----------------|
| Loopback TCP listener | Ephemeral port on `127.0.0.1`; discoverable by local processes | Loopback-only bind; dynamic port; short-lived process lifetime |
| Browser-mediated requests to loopback | Attacker-controlled web content in the user's regular browser can send cross-origin requests to `127.0.0.1:<port>` when browser policy and cookie rules permit | Application-level auth (M11) and CSRF protection (M14) on mutating routes; browser CORS/PNA/`SameSite` restrictions are supplementary; package provides none in v0.1.0 |
| HTTP routes (including mutating endpoints) | Laravel Rust router served via Axum | Application-level auth (deferred — requirement only) |
| `GET /up` health endpoint | Public within loopback; no auth | Accepted as local-only read surface |
| WebView navigation | Application-owned `on_navigation` guard (not package-enforced) | Exact-origin match; credentials/other schemes/hosts/ports denied |
| Popup windows | Application-owned `on_new_window` (not package-enforced) | `NewWindowResponse::Deny` |
| Tauri IPC | `__TAURI__` / `__TAURI_INTERNALS__` bridge; application Tauri config | `withGlobalTauri: false`; no capabilities; commands allowlisted; default deny proven in POC (not package-enforced) |
| Application logging | stderr via `LogGuard`; request spans | Error messages must not leak `APP_KEY`, database credentials, route internals, or stack traces (deferred hardening) |
| Environment | `APP_KEY`, `APP_URL`, allowlisted application/database env | Isolated `Env`; no ambient `.env`/host variable leakage; narrow `extra_env` (`APP_NAME` only) and `database_env` (reviewed database keys only); other keys rejected; DB credentials never logged |

### 4.4 Mitigations

> **Status key:** `Implemented and tested` = implemented in `laravel-rust-desktop` and covered by package tests; `Application-owned` = required Tauri/framework/application integration, not provided or enforced by the package API; `Requirement` = must be implemented by the application or a future version, unresolved in v0.1.0; `Deferred` = intentionally out of scope or not yet implemented for v0.1.0; `Proven in POC` notes validation in the feasibility POC (`poc/`), which does not by itself make a control a package guarantee. Only controls marked `Implemented and tested` are package guarantees.

| # | Mitigation | Status |
|---|------------|--------|
| M1 | Bind `127.0.0.1` only; reject non-loopback (`InvalidInput`) | Implemented and tested |
| M2 | Ephemeral dynamic port (`:0`); no fixed/reserved port | Implemented and tested |
| M3 | Reject address-in-use conflicts; bind before Laravel configures | Implemented and tested |
| M4 | WebView navigation restricted to exact loopback origin | Application-owned — mandatory Tauri integration, not package-enforced (proven in POC application-side) |
| M5 | Deny new WebView windows/popups | Application-owned — mandatory Tauri integration, not package-enforced (proven in POC application-side) |
| M6 | `withGlobalTauri: false`; no Tauri capabilities; IPC default deny | Application-owned — mandatory Tauri configuration, not package-enforced (proven in POC) |
| M7 | CSP `default-src 'self'`; `no-store`; `object-src 'none'`; `base-uri 'none'`; `frame-ancestors 'none'` | Application-owned — application route/index page, not package-enforced (proven in POC) |
| M8 | Laravel Rust `TrustHosts` rejects forged `Host` headers with `400` | Framework/application configuration, not package-enforced (proven in POC framework behavior) |
| M9 | Isolated environment; fresh `APP_KEY` per instance; no `.env` leakage | Implemented and tested |
| M10 | Short-lived server: bind at startup, shutdown on Tauri exit | Implemented and tested for bounded shutdown and failed-start cleanup; the application must call `TauriServer::shutdown()` (or `ServerHandle::shutdown()`) after `run_return` and handle every outcome. Not automatic on restart, `run()`, signals, or abrupt exit |
| M11 | Application-level authentication on mutating routes | Requirement — application responsibility, not provided by package (unresolved) |
| M12 | Sanitized logging / error messages (no `APP_KEY`, database credentials, or stack traces) | Deferred — not implemented (configuration validation redacts values; framework-derived logs and startup errors are not fully sanitized) |
| M13 | Unix-domain socket binding (future, if framework supports) | Deferred — out of scope for v0.1.0; Laravel Rust 0.6.0 is TCP-only |
| M14 | CSRF tokens on cookie/session-authenticated mutating routes; `Origin`/`Referer` validation and `SameSite` cookies as complementary defenses | Requirement — application responsibility, not provided by package (unresolved) |
| M15 | Narrow reviewed `extra_env` (`APP_NAME` only) and `database_env` (Laravel Rust database keys only) allowlists; fixed security/lifecycle configuration cannot be overridden; DB credentials kept in memory and never logged | Implemented and tested for allowlists, fixed precedence, and `DesktopConfig` `Debug`/validation redaction; end-to-end log sanitization depends on M12 (deferred) |

### 4.5 Known residual risks

| # | Residual risk | Why it remains | Acceptance / mitigation path |
|---|---------------|----------------|------------------------------|
| R1 | Any local process can connect to the ephemeral loopback port | Loopback binding restricts reachability to local processes only; no transport-level caller identity | Accepted for v0.1.0; mitigated by M11 (application auth) when required |
| R2 | No authentication on mutating HTTP endpoints | No public Laravel Rust API authenticates local callers; package provides no auth primitive | Unresolved; documented as requirement (§5.7, §6) |
| R3 | HTTP payloads unencrypted on loopback | No TLS over loopback; local processes can sniff loopback traffic (requires local privilege) | Accepted; Unix-domain socket (M13) is the future mitigation if framework supports |
| R4 | Logs/stderr may contain request context | `LogGuard` writes to stderr; local users can read it | Mitigated by M12 (to be implemented) |
| R5 | Compromised WebView is same-origin to the backend | Once navigated to loopback origin, scripts in the WebView can call the API | Accepted residual risk; M4/M7 (when applied by the application) reduce the likelihood of certain compromise paths (remote navigation, some script injection) but do not contain an already-compromised WebView — application-level authorization (M11) is the relevant control for sensitive operations |
| R6 | No forced shutdown cutoff below framework level | `shutdown_timeout`/`cut_off()` are private in Laravel Rust 0.6.0 | Accepted; documented gap (architecture §11) |
| R7 | Browser-mediated cross-origin requests from the user's regular browser (CSRF-style attacks) | A remote web attacker cannot connect directly, but can induce the user's regular browser to send requests to `127.0.0.1:<port>` when browser policy, cookie attributes, and port discovery permit; loopback binding and WebView navigation controls do not govern the regular browser; package provides no auth or CSRF protection in v0.1.0 | Accepted residual risk for v0.1.0; requires application-level auth (M11) and CSRF protection (M14) on mutating routes, especially cookie/session-authenticated ones; browser CORS/PNA/`SameSite` protections reduce exposure but are not reliable sole controls |
| R8 | Database credentials/`database_env` values could leak via logs or error messages | Values are passed in memory to the isolated environment; `LogGuard` writes to stderr; M12 sanitization is not yet implemented | Mitigated by M12 (required, not yet implemented); validation errors must name rejected keys without echoing values; application must not log credentials |

---

## 5. Detailed security controls

### 5.1 Loopback-only binding (`127.0.0.1`)

The design proposes that the package binds `StdTcpListener` on `127.0.0.1:0` internally inside `DesktopServer::start()`. Any address whose IP is not IPv4 loopback (`127.0.0.1`) is rejected with `io::ErrorKind::InvalidInput`. `0.0.0.0`, LAN addresses, and IPv6 non-loopback are all rejected.

**Security effect:** The server is not directly reachable from the network. Remote attackers cannot open a TCP connection to it from another host.

**Limitation:** Local processes on the same machine can still connect (see §3). Loopback binding also does not stop a remote attacker from inducing the user's regular browser to send requests to `127.0.0.1:<port>` (browser-mediated attack; see §4.2 and §5.8).

### 5.2 Dynamic port allocation

The port is assigned by the OS (`:0`) at bind time and read from `local_addr()`. There is no fixed port, no configurable port, and no port reuse across instances.

**Security effect:** Reduces predictability for a local attacker (they must discover the port), and avoids port-conflict denial-of-service against a fixed port.

**Limitation:** Port discovery is trivial for a local process (scan `127.0.0.1`). Dynamic allocation is obscurity, not access control.

### 5.3 Local-process access to the HTTP server

Any local process can open a TCP connection to `127.0.0.1:<port>` once the port is known. The POC's routes (`/api/poc`, `/__poc__/report`) are unauthenticated and must not ship in a real API.

**Requirement (§5.7, §6):** Mutating routes must be protected by application-level authentication. The package documents this requirement but does not implement it in v0.1.0.

### 5.4 WebView navigation restrictions

`on_navigation` allows only URLs matching the exact bound origin: scheme `http`, host `127.0.0.1`, same port, empty username, no password. Denied: other ports, `localhost` (not `127.0.0.1`), HTTPS, subdomain lookalikes (`127.0.0.1.evil.example`), userinfo/password, `file:`, `tauri:`, `about:blank`.

**Ownership:** This guard is installed by the application's Tauri integration code. The package API does not create the WebView and cannot enforce it (`docs/architecture.md` §3.3, §9); an application that omits the guard leaves the WebView unrestricted.

**Security effect:** The WebView can only render content served by the local Laravel Rust server. It cannot be navigated to remote or untrusted origins.

**Limitation:** This constrains the WebView, not arbitrary local HTTP clients. See §3.

### 5.5 Remote navigation and popup denial

Remote navigation is implicitly denied by M4 (only `http://127.0.0.1:<port>` matches). New windows/popups are explicitly denied via `on_new_window` → `NewWindowResponse::Deny`.

**Ownership:** Both the navigation guard and popup denial are application-owned Tauri integration requirements, not provided or enforced by the package API (`docs/architecture.md` §3.3, §9).

**Security effect:** When configured by the application, prevents the WebView from opening attacker-controlled windows or navigating to remote pages.

### 5.6 Tauri IPC exposure and command allowlisting

Tauri config: `withGlobalTauri: false`, empty `capabilities`, no permissions, no custom commands/plugins. The POC proves `window.__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows")` is **denied** — the default capability/allowlist blocks unbound IPC.

**Ownership:** This is application-owned Tauri configuration (`tauri.conf.json` / builder); the package does not ship or enforce Tauri configuration (`docs/architecture.md` §3.3, §9).

**Security effect:** When configured by the application, the WebView cannot invoke arbitrary Tauri system APIs or plugins. Only explicitly allowlisted commands are exposed.

**v0.1.0 position:** No custom commands are defined. If future versions add commands for privileged local APIs, they must be narrowly scoped and never grant a blanket `remote` capability for the loopback origin.

### 5.7 Authentication requirements for local API endpoints

**Unresolved.** v0.1.0 provides no authentication mechanism. The design position is:

- Read-only endpoints (e.g. `GET /up`) may remain unauthenticated within the loopback boundary (accepted residual risk R1/R2).
- Mutating endpoints (`POST`, `PUT`, `DELETE`, etc.) **require** application-level authentication before exposure.
- The package must not imply that loopback binding or origin validation authenticates callers.
- A concrete mechanism (session, token, API key, local socket auth) is a post-v0.1.0 decision and must be designed against the threat model (R1: any local process can connect).

### 5.8 CSRF and mutating-request considerations

Laravel Rust CSRF protection (if any) is route/middleware configured by the application. The POC uses in-memory session (`SESSION_DRIVER=memory`) and shows no CSRF middleware.

**Position:** CSRF protection is **not optional solely because the WebView is intended to be same-origin**. An external website opened in the user's regular browser may attempt cross-origin requests to the loopback server. Whether those requests carry session cookies depends on cookie attributes (`SameSite`, `Secure`), browser policy, and request context (cross-site vs same-site) — cross-site requests do not necessarily carry cookies, but when cookie configuration and browser policy permit it, they can. Application-level authentication does not automatically prevent CSRF: cookie/session authentication relies on ambient browser credentials (which the browser may attach automatically when policy permits), whereas bearer-token authentication (token in an `Authorization` header) is non-ambient and not automatically attached.

Therefore:

- **Cookie/session-authenticated mutating routes require CSRF protection.** If mutating routes (`POST`, `PUT`, `DELETE`, etc.) are authenticated with cookies/sessions, CSRF tokens must be enforced, independent of whether the WebView loads third-party content. SameSite cookie restrictions and server-side `Origin`/`Referer` validation are additional defenses only; they never replace CSRF tokens on authenticated mutating endpoints. There is no `Origin`-only exemption in the v0.1.0 security baseline.
- **Non-ambient bearer-token authentication** (token sent explicitly by client code, not a cookie the browser attaches automatically) does not carry the same CSRF exposure, but this is a separate authentication decision from session-based auth.

**Browser protections and residual risk.** An attacker-controlled page in the regular browser can send simple cross-origin requests (forms, images, navigations) and, depending on browser policy and server headers, other requests. CORS normally prevents the attacker from reading responses, and browser features such as Private Network Access/local network access, mixed-content restrictions, and `SameSite`/`Secure` cookie rules can reduce or block some requests — but these are browser-dependent, outside the application's control, and must not be treated as the sole defense. The WebView navigation guard (M4) and CSP (M7) apply only to the Tauri WebView, not to the user's regular browser. `TrustHosts` (M8) rejects forged `Host` headers (including DNS-rebinding attempts) and server-side `Origin` validation can reject unexpected origins, but neither replaces CSRF tokens on cookie/session-authenticated mutating routes. The residual risk is recorded as R7.

Because authentication itself is unresolved for v0.1.0 (M11), CSRF implementation is deferred with it, but the v0.1.0 baseline requirement is fixed: cookie/session-authenticated mutating routes must enforce CSRF tokens. Applications that use non-ambient bearer tokens or expose no mutating routes may not need CSRF tokens, but CSRF must never be treated as optional based only on WebView same-origin intent.

### 5.9 CSP and WebView content restrictions

The index page sets:
- `default-src 'self'`
- `script-src 'self'`
- `style-src 'self'`
- `connect-src 'self'`
- `img-src 'self' data:`
- `object-src 'none'`
- `base-uri 'none'`
- `frame-ancestors 'none'`
- `cache-control: no-store`

**Ownership:** These headers are set by the application's route/index page. The package API does not inject or enforce CSP headers (`docs/architecture.md` §3.3, §9).

**Security effect:** When applied by the application, prevents inline scripts, remote resources, plugins, and framing of the page. The WebView loads only same-origin assets from the loopback server.

### 5.10 Secret handling and environment configuration

- `APP_KEY` is generated fresh per application instance via `Encrypter::generate_key(Cipher::Aes256Cbc)`; never persisted, never read from ambient env.
- The `Env` is isolated (`replace_env`); ambient `.env` files and host environment variables cannot alter `APP_BASE_PATH`, `APP_URL`, `APP_ENV`, `APP_DEBUG`, or security-relevant settings. `APP_BASE_PATH` is derived from the required absolute `DesktopConfig::app_base_path`, canonicalized, and set before `try_create()`; the package must not fall back to the process working directory.
- `extra_env` is validated against an explicit v0.1.0 allowlist (`APP_NAME` only); all other keys — including `APP_BASE_PATH`, `APP_ENV`, `APP_DEBUG`, `APP_URL`, `APP_KEY`, logging, cache/session/queue, and database keys — are rejected with `DesktopError::Config`, so `extra_env` cannot override fixed security/lifecycle configuration (M15).
- `database_env` is validated against a separate reviewed v0.1.0 allowlist of Laravel Rust default-connection keys (`DB_CONNECTION`, `DATABASE_URL`, `DB_MAX_CONNECTIONS`, `DB_TIME_PRECISION`, `DB_READ_HOSTS`, `DB_WRITE_URL`, `DB_STICKY`); any other key is rejected with `DesktopError::Config`. This is the supported v0.1.0 mechanism for configuring a database connection. Values are passed in memory into the isolated `Env`; they may contain credentials and must never be logged or echoed in error messages (M12, R8).
- `APP_ENV=production`, `APP_DEBUG=false` are fixed by the package in v0.1.0; overrides are deferred to a future version.

**Requirement:** Secrets (e.g. `APP_KEY`, database credentials, future API keys or auth secrets) must not be logged or included in error messages. Logging writes to stderr; local users can read stderr (R4). Validation errors may name a rejected key but must never echo its value.

### 5.11 Logging and error-message exposure

- A `LogGuard` created by the package is owned by the server task and remains alive for the task's lifetime. It is released when the task actually exits — after graceful shutdown, task failure, cancellation requested by `ServerHandle::drop()`, or runtime teardown. A dropped handle does not confirm termination. Callers should use explicit `ServerHandle::shutdown()` on the normal exit path to obtain a bounded, observable result; dropping the handle requests cancellation and process exit is the hard cutoff.
- `AlreadyInstalled` means another component installed the process-global subscriber first. In that case the package receives no guard and cannot manage its lifetime; the component that installed it must retain its own guard until process shutdown.
- The process-wide single-start gate prevents a second package-managed server from creating a competing logging lifetime in the same process. The gate is acquired after configuration validation and before listener binding or Laravel boot, and is never released after acquisition, including after startup failure, handle drop, or shutdown; another start requires a fresh process.
- Error types (`DesktopError` and `ShutdownError`) return contextual messages but must not include `APP_KEY`, database credentials, route internals, or stack traces.

**Requirement:** Audit log output for secret leakage before any production release (M12).

### 5.12 Development versus production security behavior

| Behavior | Production (v0.1.0 default) | Development (future opt-in) |
|----------|----------------------------|------------------------------|
| `APP_ENV` | `production` | `local` (opt-in, explicit) |
| `APP_DEBUG` | `false` | `true` (opt-in; may leak internals in errors) |
| `LOG_LEVEL` | `warn` | `debug`/`trace` (opt-in; more verbose stderr) |
| Auth on mutating routes | Required (M11) | May be relaxed for local dev (documented trade-off) |
| Loopback binding | Enforced (M1) | Enforced (never `0.0.0.0`, even in dev) |

**Rule:** Development conveniences never weaken the loopback-only binding or application-enforced WebView navigation restrictions. `APP_DEBUG=true` must not bypass authentication or expose `APP_KEY`.

### 5.13 Server lifetime and shutdown ownership (M10)

**Package guarantees (implemented and tested):**

- `ServerHandle::shutdown()` performs bounded graceful drain then bounded forced cancellation and distinguishes confirmed `Server` errors from `Unconfirmed` termination. `Unconfirmed` returns the still-owned handle; callers must retain or retry it.
- `TauriServer::start` runs core startup and readiness on Tauri's existing global runtime, marks itself `#[must_use]`, and attempts the same bounded shutdown if readiness fails. The cleanup result is preserved in `TauriStartError::Readiness { error, cleanup }`, so an `Unconfirmed` handle is not silently discarded.
- `TauriServer::shutdown` consumes the facade and returns the core `ShutdownError` unchanged; it performs no automatic retry.
- Dropping a live facade or handle requests task cancellation via `abort()`, which is only a safety fallback and cannot confirm termination. A task-owned `LogGuard` remains with the task until the task exits.

**Application-owned responsibilities:**

- Use `TauriServer` only from synchronous lifecycle locations (`main`, Tauri `setup` reached through a synchronous `run_return`, or code after `run_return`). Calling its blocking methods from an active Tokio runtime context panics.
- Call `TauriServer::shutdown()` after `run_return()` returns and handle all three outcomes: `Ok(())` confirms termination; `ShutdownError::Server(error)` confirms termination but must be reported as a failure; `ShutdownError::Unconfirmed { error, server }` retains the still-owned handle and requires retry or deliberate retention until nonzero process termination. Do not report a clean exit after a `Server` error or unconfirmed termination.
- In the `setup` pattern, complete fallible path preparation before starting the server, do not load the Laravel origin from configuration-declared windows created before `setup`, and explicitly shut the server down on any later fallible setup failure because Tauri panics when `setup` returns `Err`. Store the owning `TauriServer` in a caller-owned slot and publish only immutable endpoint metadata.
- Prefer pre-start over `setup`: it avoids the setup panic path and guarantees readiness before any window can load the origin. The `setup` pattern is validated with Tauri's mock runtime and on Linux/Xvfb; Windows/macOS real-event-loop validation remains pending.

**Not provided / deferred:**

- Automatic cleanup on Tauri restart paths, `App::run()`, OS signals, crashes, or abrupt process exit. `run_return()` is a post-event-loop cleanup opportunity, not an automatic guarantee; restart paths do not return normally.
- Any WebView navigation/popup guard, Tauri IPC/CSP configuration, authentication, CSRF protection, or transport security.

**Security boundary:** This lifecycle facade improves reliability around M10 only. It does **not** secure local loopback HTTP: any local process can still connect to `127.0.0.1:<port>`, `/up` remains unauthenticated, and mutating routes still require application-level authentication/CSRF. It also does not constrain what the WebView loads.

---

## 6. Authentication requirements (unresolved)

v0.1.0 does **not** implement authentication. The following requirements are recorded for a future version:

1. **Caller identity:** A local process connecting to `127.0.0.1:<port>` cannot be identified at the transport layer (no TLS client certs, no Unix socket peer credentials). Any authentication must be application-level (token in header, session cookie, etc.).
2. **Mutating routes:** `POST`/`PUT`/`DELETE` endpoints must require authentication before any production exposure.
3. **Read-only endpoints:** `GET /up` may remain unauthenticated within the loopback boundary (documented residual risk).
4. **Secret storage:** Any auth secret must be isolated from ambient env and never logged.
5. **WebView auth:** Cookie/session/token handling inside the WebView (login redirects, token storage) is a separate, unsolved design problem (noted in the POC's unresolved risks).

None of the above is implemented or specified beyond these requirements. Do not interpret loopback binding, origin validation, or CSP as satisfying them.

---

## 7. Summary of implemented controls, application requirements, and unresolved risks

| Category | Controls / requirements | Boundary and residual risk |
|----------|-------------------------|----------------------------|
| Implemented and tested package controls | Loopback-only bind (M1); dynamic ephemeral port (M2); fail on address-in-use and bind before Laravel configures (M3); isolated environment with fresh `APP_KEY` (M9); one-shot server lifecycle and bounded graceful shutdown (M10); reviewed `extra_env`/`database_env` allowlists with fixed precedence and configuration redaction (M15). | Package guarantees cover server lifecycle, fixed configuration, and the reviewed allowlists only. Loopback does not authenticate local processes; browser-mediated requests (R7) and local stderr readers (R4) remain. M15's end-to-end log sanitization depends on M12 and is not claimed. |
| Application-owned integration requirements | Exact-origin WebView navigation (M4); popup denial (M5); Tauri IPC configuration (M6); CSP headers (M7); authentication on mutating routes (M11); CSRF tokens on cookie/session-authenticated mutating routes (M14); calling `TauriServer::shutdown()` (or `ServerHandle::shutdown()`) after `run_return` and handling every outcome; completing setup cleanup and avoiding blocking calls from async contexts. | Not provided or enforced by the package API; omitting them leaves the WebView or mutating routes exposed or leaks an unconfirmed server. `TrustHosts` (M8) is framework/application configuration, not a package control. |
| Deferred / unresolved | Sanitized logging and error messages (M12); concrete authentication mechanism; WebView login/session/token flow; Unix-domain socket binding (M13, out of scope for v0.1.0). | M12 is **not implemented**: configuration validation redacts rejected values, but framework-derived startup and log output is not fully sanitized (R4, R8). Authentication and CSRF remain unresolved application responsibilities. |
| Assumed / accepted risks | Local processes can reach the port (R1); compromised WebView is same-origin (R5); no forced shutdown cutoff below framework level (R6); unencrypted loopback payloads (R3); local log readers can read stderr (R4). | Accepted for v0.1.0 per §4.5; any stronger boundary requires application-level authentication and/or framework support that does not yet exist. |

**Ownership note:** M1–M3, M9, M10, and the configuration allowlist/redaction portion of M15 are implemented and tested package responsibilities. M10: bounded shutdown is provided by `ServerHandle::shutdown()`; `TauriServer::start` attempts cleanup on readiness failure and preserves the cleanup result, and `TauriServer::shutdown` returns `ShutdownError` unchanged. Dropping `ServerHandle` or `TauriServer` requests cancellation without confirming termination and remains a safety fallback; post-`run_return` cleanup remains application-driven and is not automatic on restart, `run()`, signals, or abrupt exit. M4–M7 are application-owned Tauri/framework integration requirements that the package API cannot enforce. M8 is framework/application configuration. M11 and M14 are application requirements and are not provided by the package. M12 is required but not implemented.

**Bottom line:** The v0.1.0 security boundary is **loopback-local**. Loopback binding blocks direct remote network connections, and application-enforced WebView restrictions constrain what the WebView loads when correctly configured, but neither prevents browser-mediated requests from the user's regular browser (a remote web attacker acting through the browser, §4.2 and §5.8) nor authenticates local processes to the HTTP API. The `TauriServer` lifecycle facade improves startup/shutdown reliability and error ownership but does not secure local HTTP or the WebView. Any stronger boundary requires application-level authentication and/or framework support that does not yet exist. Package guarantees cover server lifecycle, fixed configuration, and the reviewed allowlists only; WebView/Tauri controls, authentication/CSRF, and M12 sanitization remain mandatory application responsibilities or deferred work.
