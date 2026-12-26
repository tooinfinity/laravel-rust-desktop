//! Loopback HTTP server ownership, readiness, and graceful shutdown.

use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::Arc;
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc, oneshot};
use url::Url;

use crate::app;

/// How long shutdown waits for in-flight requests before reporting failure.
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
                "server did not finish graceful shutdown within {} ms",
                SHUTDOWN_TIMEOUT.as_millis()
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
pub struct ServerHandle {
    addr: SocketAddr,
    base_url: String,
    origin: Url,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<tauri::async_runtime::JoinHandle<io::Result<()>>>,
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
    pub async fn shutdown(mut self) -> Result<(), ServerError> {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }

        let Some(task) = self.task.take() else {
            return Ok(());
        };

        match tokio::time::timeout(SHUTDOWN_TIMEOUT, task).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(error))) => Err(ServerError::Io(error)),
            Ok(Err(error)) => Err(ServerError::Startup(format!("server task failed: {error}"))),
            Err(_) => Err(ServerError::ShutdownTimeout),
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
    start_server_with_slow_signal(bound, Arc::new(Notify::new())).await
}

async fn start_server_with_slow_signal(
    bound: BoundLoopback,
    slow_started: Arc<Notify>,
) -> Result<StartedPoc, ServerError> {
    let BoundLoopback {
        listener: std_listener,
        addr,
        base_url,
        origin,
    } = bound;

    let (report_tx, report_rx) = mpsc::unbounded_channel();
    let application = app::configure_with_slow_signal(&base_url, report_tx, slow_started)
        .try_create()
        .map_err(|error| ServerError::Startup(error.to_string()))?;
    application
        .boot()
        .await
        .map_err(|error| ServerError::Startup(error.to_string()))?;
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
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::{
        BoundLoopback, ServerError, start_server, start_server_with_slow_signal, wait_for_ready,
    };
    use serde_json::Value;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;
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
            let started = start_server(bound).await.unwrap();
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
            let started = start_server_with_slow_signal(bound, Arc::clone(&slow_started))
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
        assert!(timeout.to_string().contains("graceful shutdown"));
    }
}
