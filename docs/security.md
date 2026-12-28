# Security model: Laravel Rust Desktop v0.1.0

**Repository:** `tooinfinity/laravel-rust-desktop`
**Branch:** `docs/define-v0-1-0-scope`
**Status:** Design proposal — documentation only. No production code is implemented or modified by this document.

---

## 1. Purpose

This document defines the security model and threat boundaries for `laravel-rust-desktop` v0.1.0. It establishes what the design protects, what it assumes, what it explicitly does **not** protect, and what remains an unresolved decision.

The core premise: **laravel-rust-desktop serves a Laravel Rust application over loopback HTTP to a local Tauri WebView.** The threat model is therefore a **local-desktop** model: the server is reachable only by processes on the same machine, and the WebView is the intended client.

---

## 2. Core security principles

1. **Loopback-only binding.** The HTTP server binds exclusively to `127.0.0.1` (never `0.0.0.0`, never a LAN address, never an IPv6 non-loopback address). The port is ephemeral (`:0`), assigned by the OS at bind time.
2. **Least-privilege WebView.** The WebView navigates only to the exact loopback origin the server bound to. Remote navigation, HTTPS, other hosts, other ports, URL credentials, `file:`, `tauri:`, and `about:blank` are denied. New windows (popups) are denied.
3. **Minimal Tauri IPC surface.** `withGlobalTauri: false`; no capability files; no permissions; no custom commands or plugins in v0.1.0. IPC is allowlisted to specific commands only; the default (proven in the POC) is that `__TAURI_INTERNALS__.invoke` calls are denied.
4. **No transport-layer authentication.** Loopback binding restricts **reachability** to local processes; it does **not** authenticate any caller. There is no TLS, no mTLS, no Unix-domain socket, and no shared secret at the transport layer in v0.1.0.
5. **Application-owned authentication.** Authentication (if any) on mutating HTTP endpoints is the application's responsibility, implemented at the route/middleware layer. The package provides no auth primitive in v0.1.0.
6. **Fail closed on startup.** If binding, booting, or `DesktopServer::start()` fails, the package returns an error and cleans up owned resources rather than exposing a partially-started server. Readiness failure (`wait_for_ready` timeout) is a separate concern: the server remains running after a readiness timeout, and the caller owns cleanup — it must explicitly shut down the server rather than drop the handle. See `docs/api-design.md` §4.2 and §4.5 for the required sequence.

---

## 3. Critical limitation: loopback ≠ authentication

> **Loopback-only binding (`127.0.0.1`) does not authenticate local processes.**

A dynamic ephemeral port is still a **listening TCP socket on the loopback interface**. Any local user or process on the same machine can connect to it (e.g. by scanning `127.0.0.1` or by discovering the port). Loopback binding means "only local processes can reach it" — it does **not** mean "only the WebView can reach it."

This is inherent to any local HTTP desktop server and must be accepted, or mitigated by:

- Application-level authentication on mutating routes (not provided by the package in v0.1.0).
- Keeping the server short-lived (bind at startup, shut down on exit).
- Optionally, in the future, a Unix-domain socket if Laravel Rust ever supports non-TCP hosts (it does not in 0.6.0).

**This document does not invent a complete authentication mechanism.** The implementation has not established one. Authentication requirements are documented (§9) as requirements and unresolved decisions, not as implemented behavior.

Likewise, **WebView navigation restrictions do not authenticate local processes to the HTTP API.** Navigation security controls what the WebView may load; API authentication controls which local processes may call the backend. These are orthogonal concerns (the POC makes this distinction explicitly).

---

## 4. Threat model

### 4.1 Assets and sensitive boundaries

| Asset | Sensitivity | Boundary |
|-------|-------------|----------|
| Laravel Rust application instance (routes, controllers, business logic) | High | Exposed via loopback HTTP to local processes only |
| `APP_KEY` / application encryption key | High | In-memory only; generated fresh per instance; never transmitted |
| Request/response payloads (potentially user data) | Medium | Loopback HTTP, no TLS; readable by any local process that connects |
| Server process / logging output | Medium | `LogGuard` writes to stderr; may contain request context |
| Tauri IPC surface | Medium | Allowlisted commands only; default deny for unbound invocations |
| WebView rendering context | Medium | Loads only loopback origin; CSP restricts embedded content |

### 4.2 Potential attackers

| Attacker | Capability | Motivation |
|----------|------------|------------|
| **Local malicious process** (any user process on the same machine) | Can open TCP connections to `127.0.0.1:<ephemeral-port>`; can scan loopback ports | Read or mutate backend state; exfiltrate `APP_KEY`-derived data; issue unauthenticated mutating requests |
| **Local untrusted user** | Same as above, plus file-system access to logs/stderr | Read application logs; extract request context or secrets from stderr |
| **Compromised WebView / third-party script** (if navigation restriction is bypassed or third-party content is loaded) | Same-origin to the loopback origin once navigated there | Call the backend API from within the WebView; read responses |
| **Remote attacker (network)** | **None** — server is loopback-only; not reachable from the network | N/A (out of scope by design) |

### 4.3 Attack surfaces

| Surface | Description | v0.1.0 control |
|---------|-------------|----------------|
| Loopback TCP listener | Ephemeral port on `127.0.0.1`; discoverable by local processes | Loopback-only bind; dynamic port; short-lived process lifetime |
| HTTP routes (including mutating endpoints) | Laravel Rust router served via Axum | Application-level auth (deferred — requirement only) |
| `GET /up` health endpoint | Public within loopback; no auth | Accepted as local-only read surface |
| WebView navigation | `on_navigation` guard | Exact-origin match; credentials/other schemes/hosts/ports denied |
| Popup windows | `on_new_window` | `NewWindowResponse::Deny` |
| Tauri IPC | `__TAURI__` / `__TAURI_INTERNALS__` bridge | `withGlobalTauri: false`; no capabilities; commands allowlisted; default deny proven in POC |
| Application logging | stderr via `LogGuard`; request spans | Error messages must not leak `APP_KEY`, routes internals, or stack traces (deferred hardening) |
| Environment | `APP_KEY`, `APP_URL`, env vars | Isolated `Env`; no ambient `.env`/host variable leakage |

### 4.4 Mitigations

> **Status key:** `Proven in POC` = demonstrated by the feasibility POC (`poc/`), **not** implemented in `laravel-rust-desktop`; `Proposed` = part of this v0.1.0 design, not yet implemented; `Requirement` = must be implemented by the application or a future version; `Deferred` = intentionally out of scope for v0.1.0. None of the controls below are guarantees of the released package until production implementation and tests demonstrate them.

| # | Mitigation | Status |
|---|------------|--------|
| M1 | Bind `127.0.0.1` only; reject non-loopback (`InvalidInput`) | Proven in POC; proposed for production |
| M2 | Ephemeral dynamic port (`:0`); no fixed/reserved port | Proven in POC; proposed for production |
| M3 | Reject address-in-use conflicts; bind before Laravel configures | Proven in POC; proposed for production |
| M4 | WebView navigation restricted to exact loopback origin | Proven in POC; proposed for production |
| M5 | Deny new WebView windows/popups | Proven in POC; proposed for production |
| M6 | `withGlobalTauri: false`; no Tauri capabilities; IPC default deny | Proven in POC; proposed for production |
| M7 | CSP `default-src 'self'`; `no-store`; `object-src 'none'`; `base-uri 'none'`; `frame-ancestors 'none'` | Proven in POC; proposed for production (index page) |
| M8 | Laravel Rust `TrustHosts` rejects forged `Host` headers with `400` | Proven in POC; proposed for production |
| M9 | Isolated environment; fresh `APP_KEY` per instance; no `.env` leakage | Proven in POC; proposed for production |
| M10 | Short-lived server: bind at startup, shutdown on Tauri exit | Proposed |
| M11 | Application-level authentication on mutating routes | Requirement — application responsibility, not provided by package |
| M12 | Sanitized logging / error messages (no secrets, no stack traces) | Requirement — not implemented |
| M13 | Unix-domain socket binding (future, if framework supports) | Deferred — Laravel Rust 0.6.0 is TCP-only |

### 4.5 Known residual risks

| # | Residual risk | Why it remains | Acceptance / mitigation path |
|---|---------------|----------------|------------------------------|
| R1 | Any local process can connect to the ephemeral loopback port | Loopback binding restricts reachability to local processes only; no transport-level caller identity | Accepted for v0.1.0; mitigated by M11 (application auth) when required |
| R2 | No authentication on mutating HTTP endpoints | No public Laravel Rust API authenticates local callers; package provides no auth primitive | Unresolved; documented as requirement (§9) |
| R3 | HTTP payloads unencrypted on loopback | No TLS over loopback; local processes can sniff loopback traffic (requires local privilege) | Accepted; Unix-domain socket (M13) is the future mitigation if framework supports |
| R4 | Logs/stderr may contain request context | `LogGuard` writes to stderr; local users can read it | Mitigated by M12 (to be implemented) |
| R5 | Compromised WebView is same-origin to the backend | Once navigated to loopback origin, scripts in the WebView can call the API | Accepted residual risk; M4/M7 reduce the likelihood of certain compromise paths (remote navigation, some script injection) but do not contain an already-compromised WebView — application-level authorization (M11) is the relevant control for sensitive operations |
| R6 | No forced shutdown cutoff below framework level | `shutdown_timeout`/`cut_off()` are private in Laravel Rust 0.6.0 | Accepted; documented gap (architecture §11) |

---

## 5. Detailed security controls

### 5.1 Loopback-only binding (`127.0.0.1`)

The design proposes that the package binds `StdTcpListener` on `127.0.0.1:0`. `BoundLoopback::bind_on()` rejects any address whose IP is not `IPv4 localhost` with `io::ErrorKind::InvalidInput`. `0.0.0.0`, LAN addresses, and IPv6 non-loopback are all rejected.

**Security effect:** The server is not reachable from the network. Remote attackers cannot reach it directly.

**Limitation:** Local processes on the same machine can still connect. See §3.

### 5.2 Dynamic port allocation

The port is assigned by the OS (`:0`) at bind time and read from `local_addr()`. There is no fixed port, no configurable port, and no port reuse across instances.

**Security effect:** Reduces predictability for a local attacker (they must discover the port), and avoids port-conflict denial-of-service against a fixed port.

**Limitation:** Port discovery is trivial for a local process (scan `127.0.0.1`). Dynamic allocation is obscurity, not access control.

### 5.3 Local-process access to the HTTP server

Any local process can open a TCP connection to `127.0.0.1:<port>` once the port is known. The POC's routes (`/api/poc`, `/__poc__/report`) are unauthenticated and must not ship in a real API.

**Requirement (§9):** Mutating routes must be protected by application-level authentication. The package documents this requirement but does not implement it in v0.1.0.

### 5.4 WebView navigation restrictions

`on_navigation` allows only URLs matching the exact bound origin: scheme `http`, host `127.0.0.1`, same port, empty username, no password. Denied: other ports, `localhost` (not `127.0.0.1`), HTTPS, subdomain lookalikes (`127.0.0.1.evil.example`), userinfo/password, `file:`, `tauri:`, `about:blank`.

**Security effect:** The WebView can only render content served by the local Laravel Rust server. It cannot be navigated to remote or untrusted origins.

**Limitation:** This constrains the WebView, not arbitrary local HTTP clients. See §3.

### 5.5 Remote navigation and popup denial

Remote navigation is implicitly denied by M4 (only `http://127.0.0.1:<port>` matches). New windows/popups are explicitly denied via `on_new_window` → `NewWindowResponse::Deny`.

**Security effect:** Prevents the WebView from opening attacker-controlled windows or navigating to remote pages.

### 5.6 Tauri IPC exposure and command allowlisting

Tauri config: `withGlobalTauri: false`, empty `capabilities`, no permissions, no custom commands/plugins. The POC proves `window.__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows")` is **denied** — the default capability/allowlist blocks unbound IPC.

**Security effect:** The WebView cannot invoke arbitrary Tauri system APIs or plugins. Only explicitly allowlisted commands are exposed.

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

- **Cookie/session-authenticated mutating routes require CSRF protection.** If mutating routes (`POST`, `PUT`, `DELETE`, etc.) are authenticated with cookies/sessions, CSRF tokens must be enforced, independent of whether the WebView loads third-party content. SameSite cookie restrictions and server-side `Origin`/`Referer` validation are complementary defenses; they do not replace CSRF tokens on authenticated mutating endpoints. A server-side `Origin` check alone may be acceptable only under a documented threat model where the application explicitly accepts the residual risks of origin-spoofing and same-site request forgery.
- **Non-ambient bearer-token authentication** (token sent explicitly by client code, not a cookie the browser attaches automatically) does not carry the same CSRF exposure, but this is a separate authentication decision from session-based auth.

Since authentication itself is unresolved for v0.1.0 (M11), CSRF requirements are correspondingly deferred: document the chosen authentication mechanism before deciding whether CSRF protection applies. If the application chooses cookie/session auth for mutating routes, CSRF protection is required; if it chooses non-ambient bearer tokens or avoids mutating routes entirely, CSRF may be unnecessary. Do not present CSRF as optional based only on WebView same-origin intent.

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

**Security effect:** Prevents inline scripts, remote resources, plugins, and framing of the page. The WebView loads only same-origin assets from the loopback server.

### 5.10 Secret handling and environment configuration

- `APP_KEY` is generated fresh per application instance via `Encrypter::generate_key(Cipher::Aes256Cbc)`; never persisted, never read from ambient env.
- The `Env` is isolated (`replace_env`); ambient `.env` files and host environment variables cannot alter `APP_URL`, `APP_ENV`, `APP_DEBUG`, or security-relevant settings.
- `APP_ENV=production`, `APP_DEBUG=false` are fixed by the package in v0.1.0; overrides are deferred to a future version.

**Requirement:** Secrets (e.g. future API keys, auth secrets) must not be logged or included in error messages. Logging writes to stderr; local users can read stderr (R4).

### 5.11 Logging and error-message exposure

- `LogGuard` is held for the backend lifetime and dropped only after confirmed shutdown termination.
- Error types (`DesktopError`, `ShutdownError`) return contextual messages but must not include `APP_KEY`, route internals, or stack traces.
- `AlreadyInstalled` (subscriber already present) degrades gracefully to the existing subscriber rather than failing startup — no fatal error that could leak state.

**Requirement:** Audit log output for secret leakage before any production release (M12).

### 5.12 Development versus production security behavior

| Behavior | Production (v0.1.0 default) | Development (future opt-in) |
|----------|----------------------------|------------------------------|
| `APP_ENV` | `production` | `local` (opt-in, explicit) |
| `APP_DEBUG` | `false` | `true` (opt-in; may leak internals in errors) |
| `LOG_LEVEL` | `warn` | `debug`/`trace` (opt-in; more verbose stderr) |
| Auth on mutating routes | Required (M11) | May be relaxed for local dev (documented trade-off) |
| Loopback binding | Enforced (M1) | Enforced (never `0.0.0.0`, even in dev) |

**Rule:** Development conveniences never weaken the loopback-only binding or navigation restrictions. `APP_DEBUG=true` must not bypass authentication or expose `APP_KEY`.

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

## 7. Summary of proposed controls vs. assumptions

| Proposed v0.1.0 controls (not yet implemented) | Assumed / accepted risk | Not provided (unresolved) |
|-------------------------------|-------------------------|---------------------------|
| Loopback-only bind; remote unreachable | Local processes can reach the port | Transport-level caller authentication |
| Exact-origin WebView navigation | Compromised WebView is same-origin | WebView login/session/token flow |
| Popup denial; IPC default deny | Local log readers (stderr) | CSRF tokens on mutating routes |
| Dynamic ephemeral port | Port is discoverable locally | Concrete auth mechanism |
| Isolated env; fresh `APP_KEY` per instance | Unencrypted loopback payloads | Unix-domain socket binding |

**Bottom line:** The v0.1.0 security boundary is **loopback-local**. It protects against remote network attackers and constrains the WebView, but it does **not** authenticate local processes to the HTTP API. Any stronger boundary requires application-level authentication and/or framework support that does not yet exist.
