//! Loopback HTTP server ownership, readiness, and graceful shutdown.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Duration;

use laravel::foundation::{LogGuard, LoggingError};
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, oneshot};
use url::Url;

use crate::app;

/// Per-phase shutdown deadline.
///
/// The graceful-shutdown phase and the forced-cancellation phase each get up
/// to this much time, so the worst-case total shutdown time is
/// `2 * SHUTDOWN_TIMEOUT`. A task stuck in non-yielding synchronous work may
/// not reach a cancellation point even after `abort()`, so cancellation cannot
/// always be confirmed within the deadline.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors returned while starting or shutting down the POC server.
#[derive(Debug)]
pub enum ServerError {
    Io(io::Error),
    Startup(String),
    ShutdownTimeout,
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "server I/O error: {error}"),
            Self::Startup(error) => write!(f, "Laravel startup failed: {error}"),
            Self::ShutdownTimeout => write!(
                f,
                "server did not finish shutdown within the per-phase deadline of {} ms (graceful shutdown plus forced cancellation, worst case {} ms)",
                SHUTDOWN_TIMEOUT.as_millis(),
                (SHUTDOWN_TIMEOUT.as_millis() * 2)
            ),
        }
    }
}

impl std::error::Error for ServerError {}

impl From<io::Error> for ServerError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// Errors returned by [`ServerHandle::shutdown`].
#[derive(Debug)]
pub enum ShutdownError {
    /// Shutdown failed after the server task's termination was confirmed.
    Server(ServerError),
    /// Both shutdown deadlines elapsed before termination could be confirmed.
    ///
    /// The returned [`ServerHandle`] still owns the server task and its logging
    /// guard. Callers must retain the handle or retry `shutdown` on it; dropping
    /// the handle detaches the potentially still-running task.
    Unconfirmed {
        error: ServerError,
        server: Box<ServerHandle>,
    },
}

impl fmt::Display for ShutdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(error) => error.fmt(f),
            Self::Unconfirmed { error, .. } => write!(
                f,
                "{error}; server task termination could not be confirmed and the caller still owns the handle"
            ),
        }
    }
}

impl std::error::Error for ShutdownError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Server(error) | Self::Unconfirmed { error, .. } => Some(error),
        }
    }
}

/// A loopback listener bound before Laravel is configured, so `APP_URL` can
/// include the dynamic port and the port stays reserved during boot.
#[derive(Debug)]
pub struct BoundLoopback {
    listener: StdTcpListener,
    addr: SocketAddr,
    base_url: String,
    origin: Url,
}

impl BoundLoopback {
    /// Binds an ephemeral port on `127.0.0.1:0`.
    pub fn bind() -> io::Result<Self> {
        Self::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
    }

    /// Binds a caller-provided loopback address.
    ///
    /// Production uses [`bind`](Self::bind) with port zero. This entry point
    /// exists so tests can target a dynamically reserved occupied port.
    pub fn bind_on(addr: SocketAddr) -> io::Result<Self> {
        if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "POC server may only bind 127.0.0.1",
            ));
        }

        let listener = StdTcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");
        let origin = Url::parse(&base_url)
            .map_err(|error| io::Error::other(format!("invalid base URL: {error}")))?;

        Ok(Self {
            listener,
            addr,
            base_url,
            origin,
        })
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn origin(&self) -> &Url {
        &self.origin
    }
}

/// A running Laravel Rust server task owned by Tauri's async runtime.
///
/// The handle owns the logging [`LogGuard`] for the entire backend lifetime
/// and the server [`JoinHandle`] until [`shutdown`](Self::shutdown) consumes it.
/// If shutdown cannot confirm task termination, [`ShutdownError::Unconfirmed`]
/// returns the still-owned handle so the caller explicitly decides to retain
/// or retry it. Dropping that returned handle would detach the task and drop
/// the logging guard; a task stuck in non-yielding synchronous work cannot be
/// forced to terminate, so process exit is the only remaining cutoff.
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    base_url: String,
    origin: Url,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<tauri::async_runtime::JoinHandle<io::Result<()>>>,
    log_guard: Option<LogGuard>,
    abort_requested: bool,
}

impl ServerHandle {
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn origin(&self) -> &Url {
        &self.origin
    }

    /// Stops accepting connections and waits for in-flight requests to drain.
    ///
    /// The shutdown signal is sent to the server task and the task is awaited
    /// in two phases, each bounded by [`SHUTDOWN_TIMEOUT`]:
    ///
    /// 1. Graceful shutdown — the task is awaited as it drains in-flight
    ///    requests.
    /// 2. Forced cancellation — if phase 1 times out, the task is aborted and
    ///    awaited again as it reaches cancellation points.
    ///
    /// The worst-case total is `2 * SHUTDOWN_TIMEOUT`. A task stuck in
    /// non-yielding synchronous work may not reach a cancellation point even
    /// after `abort()`, so cancellation cannot always be confirmed.
    ///
    /// On success or on any error where termination is confirmed, the logging
    /// guard is dropped and the handle is consumed. On a double timeout,
    /// [`ShutdownError::Unconfirmed`] is returned with the still-owned
    /// [`ServerHandle`], retaining both the task handle and the logging guard.
    /// Callers must retain that handle or retry `shutdown` on it; dropping it
    /// detaches the task.
    ///
    /// Shutdown consumes the handle so a caller cannot accidentally drop it
    /// after an unconfirmed attempt. Retrying shutdown on the returned handle
    /// is safe.
    pub async fn shutdown(self) -> Result<(), ShutdownError> {
        self.shutdown_with_timeout(SHUTDOWN_TIMEOUT).await
    }

    async fn shutdown_with_timeout(mut self, timeout: Duration) -> Result<(), ShutdownError> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }

        let Some(mut task) = self.task.take() else {
            drop(self.log_guard.take());
            return Ok(());
        };

        // Phase 1: graceful shutdown within the deadline.
        match tokio::time::timeout(timeout, &mut task).await {
            Ok(Ok(Ok(()))) => {
                drop(self.log_guard.take());
                return Ok(());
            }
            Ok(Ok(Err(error))) => {
                drop(self.log_guard.take());
                return Err(ShutdownError::Server(ServerError::Io(error)));
            }
            Ok(Err(_)) if self.abort_requested => {
                // A previous shutdown attempt already aborted the task, and it
                // has now terminated. Confirmed cancellation is expected here.
                drop(self.log_guard.take());
                return Ok(());
            }
            Ok(Err(error)) => {
                drop(self.log_guard.take());
                return Err(ShutdownError::Server(ServerError::Startup(format!(
                    "server task failed: {error}"
                ))));
            }
            Err(_) => {}
        }

        // Phase 2: forced cancellation, bounded by a second deadline. The
        // graceful-shutdown wait is bounded by `timeout`; this cancellation
        // wait is bounded by a second `timeout` so the advertised shutdown
        // bound is a guaranteed upper bound (2 * timeout in the worst case).
        self.abort_requested = true;
        task.abort();
        match tokio::time::timeout(timeout, &mut task).await {
            Ok(_) => {
                // The task terminated (cancelled, completed, or errored) after
                // the forced abort. Termination is confirmed, so release the
                // logging guard. The shutdown exceeded the graceful deadline,
                // so report a timeout.
                drop(self.log_guard.take());
                Err(ShutdownError::Server(ServerError::ShutdownTimeout))
            }
            Err(_) => {
                // Cancellation still not confirmed within the second deadline.
                // The task may still be running (e.g. stuck in non-yielding
                // synchronous work). Do not drop the logging guard while the
                // task may still be running; return ownership of the handle so
                // the caller cannot drop it implicitly.
                self.task = Some(task);
                Err(ShutdownError::Unconfirmed {
                    error: ServerError::ShutdownTimeout,
                    server: Box::new(self),
                })
            }
        }
    }
}

/// Result of starting the POC server.
pub struct StartedPoc {
    pub server: ServerHandle,
    /// Reports posted by the WebView smoke page.
    pub reports: mpsc::UnboundedReceiver<Value>,
}

/// Boots Laravel Rust and spawns its Axum router on Tauri's async runtime.
///
/// This is an async function; callers run it on `tauri::async_runtime` rather
/// than creating a second Tokio runtime.
pub async fn start_server(bound: BoundLoopback) -> Result<StartedPoc, ServerError> {
    start_server_with_slow_signal(bound, Arc::new(Notify::new()), Vec::new(), true).await
}

async fn start_server_with_slow_signal(
    bound: BoundLoopback,
    slow_started: Arc<Notify>,
    extra_env: Vec<(String, String)>,
    install_logging: bool,
) -> Result<StartedPoc, ServerError> {
    let BoundLoopback {
        listener: std_listener,
        addr,
        base_url,
        origin,
    } = bound;

    let (report_tx, report_rx) = mpsc::unbounded_channel();
    let application =
        app::configure_with_slow_signal(&base_url, report_tx, slow_started, extra_env)
            .try_create()
            .map_err(|error| ServerError::Startup(error.to_string()))?;
    application
        .boot()
        .await
        .map_err(|error| ServerError::Startup(error.to_string()))?;

    // Initialize logging through the public Laravel Rust API and retain the
    // guard for the entire backend lifetime. If a tracing subscriber is
    // already installed in the process (for example by a test harness),
    // `init_logging` reports `AlreadyInstalled`: logging still reaches that
    // subscriber, this server simply does not own the guard. Tests can disable
    // installation so the single logging test controls process-global state.
    let log_guard = if install_logging {
        match application.init_logging() {
            Ok(guard) => Some(guard),
            Err(LoggingError::AlreadyInstalled) => None,
            Err(error) => return Err(ServerError::Startup(error.to_string())),
        }
    } else {
        None
    };

    let router = application.into_router();

    let listener = TcpListener::from_std(std_listener)?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

    let task = tauri::async_runtime::spawn(async move {
        let shutdown = async move {
            let _ = shutdown_rx.await;
        };

        laravel::axum::serve(listener, router)
            .with_graceful_shutdown(shutdown)
            .await
    });

    Ok(StartedPoc {
        server: ServerHandle {
            addr,
            base_url,
            origin,
            shutdown: Some(shutdown_tx),
            task: Some(task),
            log_guard,
            abort_requested: false,
        },
        reports: report_rx,
    })
}

/// Polls `GET /up` until the server answers `200`, or until `timeout` elapses.
pub async fn wait_for_ready(origin: &Url, timeout: Duration) -> io::Result<()> {
    let addr = readiness_addr(origin)?;
    let deadline = tokio::time::Instant::now() + timeout;
    let mut last_error = None;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(addr, last_error));
        }

        let attempt_budget = remaining.min(Duration::from_millis(500));
        match tokio::time::timeout(attempt_budget, probe_ready(addr, origin)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => last_error = Some(error.to_string()),
            Err(_) => last_error = Some("probe attempt timed out".to_owned()),
        }

        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(addr, last_error));
        }
        tokio::time::sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

fn readiness_addr(origin: &Url) -> io::Result<SocketAddr> {
    if origin.scheme() != "http" || origin.host_str() != Some("127.0.0.1") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness checks only support http://127.0.0.1:<port>",
        ));
    }

    let port = origin
        .port_or_known_default()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "readiness URL has no port"))?;
    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

fn timeout_error(addr: SocketAddr, last_error: Option<String>) -> io::Error {
    let detail = last_error.unwrap_or_else(|| "no response".to_owned());
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("server at http://{addr}/up was not ready in time: {detail}"),
    )
}

async fn probe_ready(addr: SocketAddr, origin: &Url) -> io::Result<()> {
    let host = origin
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL has no host"))?;
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "GET /up HTTP/1.1\r\nHost: {host}:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    stream.write_all(request.as_bytes()).await?;
    stream.flush().await?;

    let mut response = Vec::new();
    stream.take(4096).read_to_end(&mut response).await?;
    if status_is_ok(&response) {
        Ok(())
    } else {
        let status_line = response
            .split(|byte| *byte == b'\n')
            .next()
            .unwrap_or_default();
        Err(io::Error::other(format!(
            "unexpected /up response: {}",
            String::from_utf8_lossy(status_line)
        )))
    }
}

fn status_is_ok(response: &[u8]) -> bool {
    let status_line = response
        .split(|byte| *byte == b'\n')
        .next()
        .and_then(|line| std::str::from_utf8(line).ok())
        .map(str::trim_end)
        .unwrap_or_default();

    status_line.starts_with("HTTP/") && status_line.split_whitespace().nth(1) == Some("200")
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use super::{
        BoundLoopback, ServerError, ServerHandle, ShutdownError, start_server,
        start_server_with_slow_signal, wait_for_ready,
    };
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::{Notify, oneshot};
    use url::Url;

    struct TestResponse {
        status: u16,
        headers: String,
        body: Vec<u8>,
    }

    impl TestResponse {
        fn body_text(&self) -> String {
            String::from_utf8_lossy(&self.body).into_owned()
        }
    }

    fn origin_port(origin: &Url) -> u16 {
        origin.port_or_known_default().unwrap()
    }

    async fn request(
        addr: SocketAddr,
        method: &str,
        path: &str,
        host: Option<&str>,
        content_type: Option<&str>,
        body: &[u8],
    ) -> std::io::Result<TestResponse> {
        let mut stream = TcpStream::connect(addr).await?;
        let host = host
            .map(str::to_owned)
            .unwrap_or_else(|| format!("127.0.0.1:{}", addr.port()));
        let mut request =
            format!("{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n");
        if let Some(content_type) = content_type {
            request.push_str(&format!("Content-Type: {content_type}\r\n"));
            request.push_str(&format!("Content-Length: {}\r\n", body.len()));
        }
        request.push_str("\r\n");
        stream.write_all(request.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.flush().await?;

        let mut bytes = Vec::new();
        stream.read_to_end(&mut bytes).await?;
        let split = bytes
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .ok_or_else(|| std::io::Error::other("response has no header terminator"))?;
        let head = String::from_utf8_lossy(&bytes[..split]).into_owned();
        let body = bytes[split + 4..].to_vec();
        let status = head
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|status| status.parse::<u16>().ok())
            .ok_or_else(|| std::io::Error::other("response has no status code"))?;

        Ok(TestResponse {
            status,
            headers: head,
            body,
        })
    }

    async fn get(origin: &Url, path: &str) -> TestResponse {
        let addr = SocketAddr::from(([127, 0, 0, 1], origin_port(origin)));
        request(addr, "GET", path, None, None, b"").await.unwrap()
    }

    fn tauri_block_on<F: std::future::Future>(future: F) -> F::Output {
        tauri::async_runtime::block_on(future)
    }

    /// Releases a non-yielding test task even if an assertion panics.
    struct ReleaseOnDrop(Arc<AtomicBool>);

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }

    #[test]
    fn binds_ephemeral_loopback_port_and_reports_conflicts_and_non_loopback() {
        let first = BoundLoopback::bind().unwrap();
        assert_ne!(first.addr().port(), 0);
        assert_eq!(first.addr().ip().to_string(), "127.0.0.1");
        assert!(first.base_url().starts_with("http://127.0.0.1:"));

        let conflict = BoundLoopback::bind_on(first.addr()).unwrap_err();
        assert_eq!(conflict.kind(), std::io::ErrorKind::AddrInUse);

        let non_loopback = BoundLoopback::bind_on(SocketAddr::from(([0, 0, 0, 0], 0))).unwrap_err();
        assert_eq!(non_loopback.kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn starts_serves_http_routes_and_shuts_down_gracefully() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let addr = bound.addr();
            let origin = bound.origin().clone();
            let started =
                start_server_with_slow_signal(bound, Arc::new(Notify::new()), Vec::new(), false)
                    .await
                    .unwrap();
            let server = started.server;
            let mut reports = started.reports;

            wait_for_ready(&origin, Duration::from_secs(5))
                .await
                .unwrap();

            let health = get(&origin, "/up").await;
            assert_eq!(health.status, 200);

            let page = get(&origin, "/").await;
            assert_eq!(page.status, 200);
            assert!(page.headers.to_ascii_lowercase().contains("text/html"));
            assert!(
                page.headers
                    .to_ascii_lowercase()
                    .contains("content-security-policy")
            );
            assert!(page.body_text().contains("/poc.js"));

            let script = get(&origin, "/poc.js").await;
            assert_eq!(script.status, 200);
            assert!(script.headers.to_ascii_lowercase().contains("javascript"));
            assert!(script.body_text().contains("fetch(\"/api/poc\""));

            let api = get(&origin, "/api/poc").await;
            assert_eq!(api.status, 200);
            let payload: Value = serde_json::from_slice(&api.body).unwrap();
            assert_eq!(payload["ok"], true);

            let forged_host = request(addr, "GET", "/api/poc", Some("evil.example"), None, b"")
                .await
                .unwrap();
            assert_eq!(forged_host.status, 400);

            let report_body = br#"{"ok":true,"message":"from webview"}"#;
            let report = request(
                addr,
                "POST",
                "/__poc__/report",
                None,
                Some("application/json"),
                report_body,
            )
            .await
            .unwrap();
            assert_eq!(report.status, 200);
            let received = tokio::time::timeout(Duration::from_secs(2), reports.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(received["message"], "from webview");

            server.shutdown().await.unwrap();
            let after_shutdown =
                tokio::time::timeout(Duration::from_secs(1), TcpStream::connect(addr)).await;
            assert!(
                !matches!(after_shutdown, Ok(Ok(_))),
                "closed listener should refuse new connections"
            );
        });
    }

    #[test]
    fn readiness_times_out_when_the_server_never_answers() {
        tauri_block_on(async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let stalling = tauri::async_runtime::spawn(async move {
                loop {
                    let Ok((_stream, _)) = listener.accept().await else {
                        break;
                    };
                    tokio::time::sleep(Duration::from_secs(60)).await;
                }
            });

            let origin = Url::parse(&format!("http://{addr}")).unwrap();
            let started = Instant::now();
            let error = wait_for_ready(&origin, Duration::from_millis(150))
                .await
                .unwrap_err();
            assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
            assert!(started.elapsed() >= Duration::from_millis(120));
            stalling.abort();
        });
    }

    #[test]
    fn graceful_shutdown_drains_an_in_flight_request() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let addr = bound.addr();
            let origin = bound.origin().clone();
            let slow_started = Arc::new(Notify::new());
            let started =
                start_server_with_slow_signal(bound, Arc::clone(&slow_started), Vec::new(), false)
                    .await
                    .unwrap();
            let server = started.server;
            let _reports = started.reports;

            wait_for_ready(&origin, Duration::from_secs(5))
                .await
                .unwrap();

            let slow_request = tauri::async_runtime::spawn(async move {
                request(addr, "GET", "/api/slow", None, None, b"").await
            });
            tokio::time::timeout(Duration::from_secs(2), slow_started.notified())
                .await
                .expect("slow handler did not start before shutdown");

            let shutdown_started = Instant::now();
            server.shutdown().await.unwrap();
            let shutdown_elapsed = shutdown_started.elapsed();

            let response = slow_request.await.unwrap().unwrap();
            assert_eq!(response.status, 200);
            let payload: Value = serde_json::from_slice(&response.body).unwrap();
            assert_eq!(payload["sleptMs"], 300);
            assert!(
                shutdown_elapsed >= Duration::from_millis(100),
                "shutdown returned before the in-flight request likely completed: {shutdown_elapsed:?}"
            );
        });
    }

    #[test]
    fn server_error_is_displayed_with_context() {
        let error = ServerError::Startup("broken config".to_owned());
        assert!(error.to_string().contains("broken config"));
        let timeout = ServerError::ShutdownTimeout;
        assert!(
            timeout.to_string().contains("per-phase deadline"),
            "message should document two-phase deadline: {timeout}"
        );
    }

    #[test]
    fn failed_startup_is_reported_as_startup_error() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let error = match start_server_with_slow_signal(
                bound,
                Arc::new(Notify::new()),
                vec![("APP_DEBUG".to_owned(), "maybe".to_owned())],
                false,
            )
            .await
            {
                Err(error) => error,
                Ok(_) => panic!("expected startup to fail"),
            };

            assert!(matches!(error, ServerError::Startup(_)));
        });
    }

    #[test]
    fn server_task_failure_is_reported_with_context() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let task = tauri::async_runtime::spawn(async move {
                panic!("server task died");
            });
            let server = ServerHandle {
                addr: bound.addr(),
                base_url: bound.base_url().to_owned(),
                origin: bound.origin().clone(),
                shutdown: None,
                task: Some(task),
                log_guard: None,
                abort_requested: false,
            };

            let error = server.shutdown().await.unwrap_err();
            let ShutdownError::Server(error) = error else {
                panic!("expected confirmed server error, got: {error}");
            };
            assert!(matches!(error, ServerError::Startup(_)));
            assert!(
                error.to_string().contains("server task failed"),
                "unexpected error: {error}"
            );
        });
    }

    #[test]
    fn shutdown_timeout_aborts_the_server_task_instead_of_detaching() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let (tx, mut rx) = oneshot::channel::<()>();
            let task: tauri::async_runtime::JoinHandle<io::Result<()>> =
                tauri::async_runtime::spawn(async move {
                    let _sender = tx;
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    Ok(())
                });
            let server = ServerHandle {
                addr: bound.addr(),
                base_url: bound.base_url().to_owned(),
                origin: bound.origin().clone(),
                shutdown: None,
                task: Some(task),
                log_guard: None,
                abort_requested: false,
            };

            let error = server
                .shutdown_with_timeout(Duration::from_millis(50))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                ShutdownError::Server(ServerError::ShutdownTimeout)
            ));

            // The sender was owned by the task future. When the task was
            // aborted and its future dropped, the sender was dropped and the
            // channel closed. Observing `Closed` proves the task was
            // cancelled and terminated, not left detached in the background.
            assert_eq!(
                rx.try_recv(),
                Err(oneshot::error::TryRecvError::Closed),
                "server task was not aborted/terminated after shutdown timeout"
            );
        });
    }

    #[test]
    fn double_timeout_returns_owned_handle_and_can_clean_up() {
        tauri_block_on(async {
            let bound = BoundLoopback::bind().unwrap();
            let release = Arc::new(AtomicBool::new(false));
            let _release_on_drop = ReleaseOnDrop(Arc::clone(&release));
            let release_task = Arc::clone(&release);
            let entered = Arc::new(Notify::new());
            let entered_task = Arc::clone(&entered);
            let stuck_task = tauri::async_runtime::spawn(async move {
                // Signal startup before entering non-yielding work so the test
                // can confirm the task is actually running before shutdown.
                entered_task.notify_one();
                // Non-yielding busy work: no cancellation point, so abort()
                // requests cancellation but the task does not act on it until
                // the test releases the flag.
                while !release_task.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                Ok(())
            });
            let server = ServerHandle {
                addr: bound.addr(),
                base_url: bound.base_url().to_owned(),
                origin: bound.origin().clone(),
                shutdown: None,
                task: Some(stuck_task),
                log_guard: None,
                abort_requested: false,
            };

            // Confirm the task has started its non-yielding loop before
            // beginning shutdown deadlines. Without this, abort() may cancel a
            // task that has not yet been scheduled.
            entered.notified().await;

            // Both phases time out because the stuck task never terminates.
            let failure = server
                .shutdown_with_timeout(Duration::from_millis(50))
                .await
                .unwrap_err();
            let server = match failure {
                ShutdownError::Unconfirmed { error, server } => {
                    assert!(matches!(error, ServerError::ShutdownTimeout));
                    *server
                }
                other => panic!("expected unconfirmed shutdown, got: {other}"),
            };

            // Ownership is explicit: the returned handle still owns the task.
            assert!(
                server.task.is_some(),
                "task handle should be returned owned after double timeout"
            );

            // Release the task and retry shutdown so the test cleans up
            // everything it started and verifies the handle is usable.
            release.store(true, Ordering::SeqCst);
            server
                .shutdown_with_timeout(Duration::from_secs(2))
                .await
                .expect("released task should terminate and allow retry");
        });
    }

    #[test]
    fn logging_guard_is_retained_on_unconfirmed_shutdown_and_reuse_is_tolerated() {
        tauri_block_on(async {
            // This is the only test that enables Laravel logging, so the
            // process-global tracing subscriber state is deterministic.
            let first_bound = BoundLoopback::bind().unwrap();
            let first_origin = first_bound.origin().clone();
            let started = start_server(first_bound).await.unwrap();
            let mut first = started.server;
            wait_for_ready(&first_origin, Duration::from_secs(5))
                .await
                .unwrap();
            let guard = first
                .log_guard
                .take()
                .expect("first init_logging should install a LogGuard");

            // A second startup cannot install another global subscriber:
            // `init_logging` reports `AlreadyInstalled` and degrades
            // gracefully, logging to the existing subscriber instead of
            // failing startup.
            let second_bound = BoundLoopback::bind().unwrap();
            let second_origin = second_bound.origin().clone();
            let started = start_server(second_bound).await.unwrap();
            let second = started.server;
            wait_for_ready(&second_origin, Duration::from_secs(5))
                .await
                .unwrap();
            assert!(
                second.log_guard.is_none(),
                "second init_logging should observe AlreadyInstalled"
            );
            assert_eq!(get(&second_origin, "/up").await.status, 200);
            second.shutdown().await.unwrap();

            // Shut down the first server's task while keeping its real guard.
            first.shutdown().await.unwrap();

            let bound = BoundLoopback::bind().unwrap();
            let release = Arc::new(AtomicBool::new(false));
            let _release_on_drop = ReleaseOnDrop(Arc::clone(&release));
            let release_task = Arc::clone(&release);
            let entered = Arc::new(Notify::new());
            let entered_task = Arc::clone(&entered);
            let stuck_task = tauri::async_runtime::spawn(async move {
                // Signal startup before entering non-yielding work so the test
                // can confirm the task is actually running before shutdown.
                entered_task.notify_one();
                while !release_task.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                Ok(())
            });
            let server = ServerHandle {
                addr: bound.addr(),
                base_url: bound.base_url().to_owned(),
                origin: bound.origin().clone(),
                shutdown: None,
                task: Some(stuck_task),
                log_guard: Some(guard),
                abort_requested: false,
            };

            // Confirm the task has started its non-yielding loop before
            // beginning shutdown deadlines. Without this, abort() may cancel a
            // task that has not yet been scheduled.
            entered.notified().await;

            let failure = server
                .shutdown_with_timeout(Duration::from_millis(50))
                .await
                .unwrap_err();
            let server = match failure {
                ShutdownError::Unconfirmed { error, server } => {
                    assert!(matches!(error, ServerError::ShutdownTimeout));
                    *server
                }
                other => panic!("expected unconfirmed shutdown, got: {other}"),
            };
            assert!(
                server.log_guard.is_some(),
                "logging guard must remain owned on unconfirmed shutdown"
            );

            release.store(true, Ordering::SeqCst);
            server
                .shutdown_with_timeout(Duration::from_secs(2))
                .await
                .expect("released task should terminate and release the guard");
        });
    }
}
