//! Desktop server startup and task ownership.

use std::future::Future;
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use laravel::Application;
use laravel::config::Config;
use laravel::foundation::LoggingError;
use laravel::routing::Routing;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio::time::sleep;
use url::Url;

use crate::config::DesktopConfig;
use crate::error::{BootError, DesktopError, RuntimeError, ShutdownError};
use crate::listener::BoundLoopback;

type RoutingCallback = Box<dyn FnOnce(&mut Routing, &Config) + Send + 'static>;

static START_GATE: AtomicBool = AtomicBool::new(false);

/// Per-phase shutdown deadline.
///
/// The graceful-shutdown phase and the forced-cancellation phase each get up
/// to this much time, so the worst-case total shutdown time is
/// `2 * SHUTDOWN_TIMEOUT`. A task stuck in non-yielding synchronous work may
/// not reach a cancellation point even after `abort()`, so cancellation cannot
/// always be confirmed within the deadline.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

fn acquire_start_gate() -> Result<(), DesktopError> {
    START_GATE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .map(|_| ())
        .map_err(|_| DesktopError::AlreadyStarted)
}

/// Entry point that validates configuration and starts a Laravel Rust server.
///
/// Only one validated start attempt is permitted per process. The process-wide
/// gate is consumed after configuration validation and before listener binding
/// or Laravel application construction, and is never released, including after
/// a startup failure or after the server handle is dropped. This avoids
/// conflicting ownership of Laravel Rust's process-global logging subscriber.
pub struct DesktopServer {
    config: DesktopConfig,
    routing: Vec<RoutingCallback>,
}

impl DesktopServer {
    /// Creates a server from the supplied configuration.
    #[must_use]
    pub fn new(config: DesktopConfig) -> Self {
        Self {
            config,
            routing: Vec::new(),
        }
    }

    /// Registers Laravel routes using the same callback shape as Laravel Rust's
    /// `ApplicationBuilder::with_routing`.
    ///
    /// Callbacks run in registration order and receive the final Laravel
    /// configuration. This seam cannot alter the isolated environment or fixed
    /// package configuration. After all callbacks run, the package registers
    /// its fixed health route at `/up`; registering another `/up` route causes
    /// application construction to fail.
    #[must_use]
    pub fn with_routing(
        mut self,
        configure: impl FnOnce(&mut Routing, &Config) + Send + 'static,
    ) -> Self {
        self.routing.push(Box::new(configure));
        self
    }

    /// Validates configuration and starts the loopback HTTP server.
    ///
    /// The startup sequence is: validate configuration; acquire the
    /// process-wide start gate; bind `127.0.0.1:0`; build the isolated
    /// environment with the dynamic `APP_URL`; call Laravel Rust's `try_create`,
    /// `boot`, `init_logging`, and `into_router`; then spawn
    /// `axum::serve(listener, router)` on Tauri's async runtime.
    ///
    /// The returned [`ServerHandle`] exposes the actual dynamically assigned
    /// local endpoint. Startup does not poll `/up` or wait for readiness;
    /// readiness is checked separately with [`wait_for_ready`], and bounded
    /// graceful shutdown is provided by [`ServerHandle::shutdown`].
    ///
    /// # Errors
    ///
    /// Returns a typed [`DesktopError`] distinguishing configuration validation,
    /// the one-shot start gate, listener binding, application construction,
    /// application boot, logging initialization, and runtime preparation.
    pub async fn start(self) -> Result<ServerHandle, DesktopError> {
        let Self { config, routing } = self;

        let validated = config.validate()?;
        acquire_start_gate()?;

        let bound = BoundLoopback::bind().map_err(DesktopError::Bind)?;
        let env = validated.isolated_env(&bound.base_url);
        let builder =
            Application::configure()
                .replace_env(env)
                .with_routing(move |routing_table, config| {
                    for configure in routing {
                        configure(routing_table, config);
                    }
                    routing_table.health("/up");
                });

        let application = builder.try_create().map_err(DesktopError::Construct)?;
        application
            .boot()
            .await
            .map_err(|error| DesktopError::Boot(BootError::new(error)))?;

        let log_guard = match application.init_logging() {
            Ok(guard) => Some(guard),
            Err(LoggingError::AlreadyInstalled) => None,
            Err(error) => return Err(DesktopError::Logging(error)),
        };

        let router = application.into_router();
        let BoundLoopback {
            listener: std_listener,
            addr,
            base_url,
            origin,
        } = bound;

        let runtime = tauri::async_runtime::handle();
        let listener = {
            let _entered = runtime.inner().enter();
            TcpListener::from_std(std_listener)
                .map_err(|error| DesktopError::Runtime(RuntimeError::Listener(error)))?
        };

        let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();

        let task = spawn_guarded_task(log_guard, async move {
            laravel::axum::serve(listener, router)
                .with_graceful_shutdown(async move {
                    let _ = shutdown_rx.await;
                })
                .await
        });

        Ok(ServerHandle {
            addr,
            base_url,
            origin,
            shutdown: Some(shutdown_tx),
            task: Some(task),
            abort_requested: false,
        })
    }
}

fn is_expected_cancellation(error: &tauri::Error) -> bool {
    matches!(error, tauri::Error::JoinError(join_error) if join_error.is_cancelled())
}

fn spawn_guarded_task<F, G>(guard: G, task: F) -> tauri::async_runtime::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
    G: Send + 'static,
{
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        task.await
    })
}

/// Owning handle to a running desktop HTTP server.
///
/// The handle owns the server task's `JoinHandle`. Any
/// [`LogGuard`](laravel::foundation::LogGuard) created by `init_logging` is
/// owned by the server task, not by this handle, so dropping the handle does
/// not release logging while the task is still running.
///
/// Bounded graceful shutdown is provided by [`ServerHandle::shutdown`], which
/// waits for in-flight requests to drain, then forces cancellation if needed,
/// and reports confirmed termination separately from unconfirmed termination.
/// Dropping the handle only requests task cancellation through `abort()`; it
/// cannot await or confirm termination.
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    base_url: String,
    origin: Url,
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<tauri::async_runtime::JoinHandle<std::io::Result<()>>>,
    abort_requested: bool,
}

impl ServerHandle {
    /// Returns the actual bound `127.0.0.1` socket address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Returns the actual loopback base URL, such as `http://127.0.0.1:43123`.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// Returns the parsed loopback origin URL.
    #[must_use]
    pub fn origin(&self) -> &Url {
        &self.origin
    }

    /// Stops accepting new connections and waits for in-flight requests to drain.
    ///
    /// Shutdown runs in two bounded phases:
    ///
    /// 1. Graceful shutdown — the shutdown signal is sent to the server task
    ///    and the task is awaited as it stops accepting and drains in-flight
    ///    requests (Axum `with_graceful_shutdown`).
    /// 2. Forced cancellation — if phase 1 times out, the task is aborted and
    ///    awaited again as it reaches cancellation points.
    ///
    /// The worst-case total is `2 * [`SHUTDOWN_TIMEOUT`]. A task stuck in
    /// non-yielding synchronous work may not reach a cancellation point even
    /// after `abort()`, so cancellation cannot always be confirmed. If the
    /// task returns an I/O error, panics, or otherwise fails while being
    /// aborted, that confirmed failure is reported through
    /// [`ShutdownError::Server`] rather than being masked by a timeout.
    ///
    /// On success or on any error where termination is confirmed, the handle
    /// is consumed. On a double timeout, [`ShutdownError::Unconfirmed`] is
    /// returned with the still-owned [`ServerHandle`], retaining the task
    /// handle. Callers must retain that handle or retry `shutdown` on it.
    /// Dropping the returned handle requests cancellation as a safety fallback
    /// but does not synchronously confirm termination.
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
            return Ok(());
        };

        // Phase 1: graceful shutdown within the deadline.
        match tokio::time::timeout(timeout, &mut task).await {
            Ok(Ok(Ok(()))) => {
                return Ok(());
            }
            Ok(Ok(Err(error))) => {
                return Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::Serve(error),
                )));
            }
            Ok(Err(error)) if self.abort_requested && is_expected_cancellation(&error) => {
                // A previous shutdown attempt already aborted the task, and it
                // has now terminated through the expected cancellation path.
                return Ok(());
            }
            Ok(Err(error)) => {
                return Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::Task(error),
                )));
            }
            Err(_) => {}
        }

        // Phase 2: forced cancellation, bounded by a second deadline.
        self.abort_requested = true;
        task.abort();
        match tokio::time::timeout(timeout, &mut task).await {
            Ok(Ok(Ok(()))) => {
                // The task completed successfully after the forced abort.
                // Termination is confirmed, but shutdown exceeded the graceful
                // deadline.
                Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::ShutdownTimeout,
                )))
            }
            Ok(Ok(Err(error))) => {
                // The task returned an I/O error as it terminated. Preserve
                // that failure instead of masking it with a timeout.
                Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::Serve(error),
                )))
            }
            Ok(Err(error)) if is_expected_cancellation(&error) => {
                // The task was cancelled by the forced abort as expected.
                // Termination is confirmed, but shutdown exceeded the graceful
                // deadline.
                Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::ShutdownTimeout,
                )))
            }
            Ok(Err(error)) => {
                // The task panicked or otherwise failed to join after the
                // forced abort. Preserve the real failure instead of masking
                // it with a timeout.
                Err(ShutdownError::Server(DesktopError::Runtime(
                    RuntimeError::Task(error),
                )))
            }
            Err(_) => {
                // Cancellation still not confirmed within the second deadline.
                // The task may still be running (for example, stuck in
                // non-yielding synchronous work). Return ownership of the
                // handle so the caller cannot drop it implicitly.
                self.task = Some(task);
                Err(ShutdownError::Unconfirmed {
                    error: DesktopError::Runtime(RuntimeError::ShutdownTimeout),
                    server: Box::new(self),
                })
            }
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Polls `GET <origin>/up` over raw TCP until the server answers `200`, or
/// until `timeout` elapses.
///
/// A single absolute deadline is established at entry; every connect, request
/// write, response-header read, and retry delay is bounded by the remaining
/// time. Binding the listener is distinct from application readiness, so this
/// does not return successfully merely because the port is bound.
///
/// `origin` must be an exact HTTP loopback origin: scheme `http`, host
/// `127.0.0.1`, an explicit nonzero port, no credentials, no query, no
/// fragment, and the root path (`/`).
pub async fn wait_for_ready(origin: &Url, timeout: Duration) -> io::Result<()> {
    let addr = readiness_addr(origin)?;
    let deadline = Instant::now() + timeout;
    let mut last_error = None;

    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(addr, last_error));
        }

        let attempt_budget = remaining.min(Duration::from_millis(500));
        match tokio::time::timeout(attempt_budget, probe_ready(addr, origin)).await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => last_error = Some(error.to_string()),
            Err(_) => last_error = Some("probe attempt timed out".to_owned()),
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timeout_error(addr, last_error));
        }
        sleep(remaining.min(Duration::from_millis(50))).await;
    }
}

fn readiness_addr(origin: &Url) -> io::Result<SocketAddr> {
    if origin.scheme() != "http" || origin.host_str() != Some("127.0.0.1") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness checks only support http://127.0.0.1:<port>",
        ));
    }

    if !origin.username().is_empty() || origin.password().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness URL must not contain credentials",
        ));
    }

    let port = origin
        .port()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "readiness URL has no port"))?;
    if port == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness URL has a zero port",
        ));
    }

    if origin.query().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness URL must not contain a query",
        ));
    }

    if origin.fragment().is_some() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness URL must not contain a fragment",
        ));
    }

    if origin.path() != "/" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "readiness URL must use the root path",
        ));
    }

    Ok(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

const MAX_RESPONSE_HEADER_BYTES: usize = 16 * 1024;

async fn probe_ready(addr: SocketAddr, origin: &Url) -> io::Result<()> {
    let host = origin
        .host_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "URL has no host"))?;
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!(
        "GET /up HTTP/1.1\r\nHost: {host}:{}\r\nConnection: close\r\n\r\n",
        addr.port()
    );
    AsyncWriteExt::write_all(&mut stream, request.as_bytes()).await?;
    AsyncWriteExt::flush(&mut stream).await?;

    let mut response = Vec::new();
    let mut chunk = [0u8; 1024];
    let header_end = loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed before complete HTTP response headers",
            ));
        }
        response.extend_from_slice(&chunk[..read]);

        if let Some(offset) = response.windows(4).position(|window| window == b"\r\n\r\n") {
            let header_end = offset + 4;
            if header_end > MAX_RESPONSE_HEADER_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "HTTP response headers exceed maximum size",
                ));
            }
            break header_end;
        }

        if response.len() > MAX_RESPONSE_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "HTTP response headers exceed maximum size",
            ));
        }
    };

    let headers = &response[..header_end];
    if status_is_ok(headers) {
        Ok(())
    } else {
        let status_line = headers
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

fn timeout_error(addr: SocketAddr, last_error: Option<String>) -> io::Error {
    let detail = last_error.unwrap_or_else(|| "no response".to_owned());
    io::Error::new(
        io::ErrorKind::TimedOut,
        format!("server at http://{addr}/up was not ready in time: {detail}"),
    )
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc::{self, SyncSender, TryRecvError};
    use std::time::Duration;

    use tokio::sync::Notify;
    use url::Url;

    use super::{DesktopServer, ServerHandle, spawn_guarded_task};
    use crate::config::DesktopConfig;
    use crate::error::{DesktopError, RuntimeError, ShutdownError};

    fn test_handle(task: tauri::async_runtime::JoinHandle<io::Result<()>>) -> ServerHandle {
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let base_url = format!("http://{addr}");
        let origin = Url::parse(&base_url).expect("origin URL");

        ServerHandle {
            addr,
            base_url,
            origin,
            shutdown: None,
            task: Some(task),
            abort_requested: false,
        }
    }

    struct DropNotifier(Option<SyncSender<()>>);

    impl Drop for DropNotifier {
        fn drop(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    struct ReleaseOnDrop(Option<SyncSender<()>>);

    impl ReleaseOnDrop {
        fn release(&mut self) {
            if let Some(sender) = self.0.take() {
                let _ = sender.send(());
            }
        }
    }

    impl Drop for ReleaseOnDrop {
        fn drop(&mut self) {
            self.release();
        }
    }

    #[test]
    fn invalid_configuration_does_not_consume_the_start_gate() {
        let config = DesktopConfig {
            app_base_path: "relative/path".into(),
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };

        let error = tauri::async_runtime::block_on(DesktopServer::new(config).start())
            .expect_err("invalid configuration must fail");

        assert!(matches!(error, DesktopError::Config(_)));
    }

    #[test]
    fn dropping_a_handle_cancels_a_pending_task_and_releases_its_guard() {
        let (dropped_tx, dropped_rx) = mpsc::sync_channel(1);
        let task = spawn_guarded_task(
            DropNotifier(Some(dropped_tx)),
            std::future::pending::<io::Result<()>>(),
        );
        let handle = test_handle(task);

        assert_eq!(dropped_rx.try_recv(), Err(TryRecvError::Empty));
        drop(handle);
        dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("cancelled task releases its task-owned guard");
    }

    #[test]
    fn dropping_a_handle_keeps_its_guard_until_the_task_future_exits() {
        let (entered_tx, entered_rx) = mpsc::sync_channel(1);
        let (release_tx, release_rx) = mpsc::sync_channel(1);
        let (dropped_tx, dropped_rx) = mpsc::sync_channel(1);
        let mut release = ReleaseOnDrop(Some(release_tx));

        let task = spawn_guarded_task(DropNotifier(Some(dropped_tx)), async move {
            entered_tx.send(()).expect("signal task entry");
            // Deliberately block the worker without yielding. Dropping the
            // public handle requests cancellation, but this future cannot be
            // destroyed until the blocking call returns.
            release_rx.recv().expect("wait for test release");
            Ok(())
        });
        let handle = test_handle(task);

        entered_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("task entered and is blocked");

        drop(handle);
        assert_eq!(
            dropped_rx.try_recv(),
            Err(TryRecvError::Empty),
            "dropping the handle must not drop the task-owned guard while the task is still alive"
        );

        release.release();
        dropped_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("guard dropped after the task exits");
    }

    #[test]
    fn shutdown_clean_drain_returns_ok() {
        tauri::async_runtime::block_on(async {
            let task = tauri::async_runtime::spawn(async move { Ok::<(), io::Error>(()) });
            let handle = test_handle(task);
            assert!(handle.shutdown().await.is_ok());
        });
    }

    #[test]
    fn shutdown_reports_panicked_task_as_task_error() {
        tauri::async_runtime::block_on(async {
            let task = tauri::async_runtime::spawn(async move {
                panic!("server task died");
            });
            let handle = test_handle(task);
            let error = handle.shutdown().await.unwrap_err();
            let ShutdownError::Server(error) = error else {
                panic!("expected confirmed server error, got: {error}");
            };
            assert!(matches!(
                error,
                DesktopError::Runtime(RuntimeError::Task(_))
            ));
        });
    }

    #[test]
    fn shutdown_preserves_serve_error_racing_with_forced_cancellation() {
        tauri::async_runtime::block_on(async {
            let (entered_tx, entered_rx) = mpsc::sync_channel(1);
            let task = tauri::async_runtime::spawn(async move {
                entered_tx.send(()).expect("signal task entry");
                // Block past the graceful deadline without yielding so the
                // forced abort cannot cancel the task before it returns its
                // I/O error.
                std::thread::sleep(Duration::from_millis(400));
                Err::<(), io::Error>(io::Error::other("serve failed during forced shutdown"))
            });
            let handle = test_handle(task);
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("task entered");

            let error = handle
                .shutdown_with_timeout(Duration::from_millis(250))
                .await
                .unwrap_err();
            let ShutdownError::Server(error) = error else {
                panic!("expected confirmed server error, got: {error}");
            };
            let DesktopError::Runtime(RuntimeError::Serve(io_error)) = error else {
                panic!("expected serve error, got: {error}");
            };
            assert_eq!(io_error.to_string(), "serve failed during forced shutdown");
        });
    }

    #[test]
    fn shutdown_reports_panic_racing_with_forced_cancellation() {
        tauri::async_runtime::block_on(async {
            let (entered_tx, entered_rx) = mpsc::sync_channel(1);
            let task = tauri::async_runtime::spawn(async move {
                entered_tx.send(()).expect("signal task entry");
                // Block past the graceful deadline without yielding so the
                // forced abort cannot cancel the task before it panics.
                std::thread::sleep(Duration::from_millis(400));
                panic!("server task panicked during forced shutdown");
            });
            let handle = test_handle(task);
            entered_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("task entered");

            let error = handle
                .shutdown_with_timeout(Duration::from_millis(250))
                .await
                .unwrap_err();
            let ShutdownError::Server(error) = error else {
                panic!("expected confirmed server error, got: {error}");
            };
            let DesktopError::Runtime(RuntimeError::Task(join_error)) = error else {
                panic!("expected task error, got: {error}");
            };
            match join_error {
                tauri::Error::JoinError(join_error) => {
                    assert!(join_error.is_panic(), "expected panic join error");
                }
                other => panic!("expected join error, got: {other}"),
            }
        });
    }

    #[test]
    fn shutdown_timeout_aborts_and_confirms_termination() {
        tauri::async_runtime::block_on(async {
            let task: tauri::async_runtime::JoinHandle<io::Result<()>> =
                tauri::async_runtime::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(3600)).await;
                    Ok(())
                });
            let handle = test_handle(task);

            let error = handle
                .shutdown_with_timeout(Duration::from_millis(50))
                .await
                .unwrap_err();
            assert!(matches!(
                error,
                ShutdownError::Server(DesktopError::Runtime(RuntimeError::ShutdownTimeout))
            ));
        });
    }

    #[test]
    fn double_timeout_returns_owned_handle_and_retry_succeeds() {
        tauri::async_runtime::block_on(async {
            let release = Arc::new(AtomicBool::new(false));
            let release_task = Arc::clone(&release);
            let entered = Arc::new(Notify::new());
            let entered_task = Arc::clone(&entered);
            let stuck_task = tauri::async_runtime::spawn(async move {
                entered_task.notify_one();
                while !release_task.load(Ordering::SeqCst) {
                    std::hint::spin_loop();
                }
                Ok::<(), io::Error>(())
            });
            let server = test_handle(stuck_task);

            // Confirm the task has entered its non-yielding loop before
            // starting shutdown deadlines.
            entered.notified().await;

            let failure = server
                .shutdown_with_timeout(Duration::from_millis(50))
                .await
                .unwrap_err();
            let server = match failure {
                ShutdownError::Unconfirmed { error, server } => {
                    assert!(matches!(
                        error,
                        DesktopError::Runtime(RuntimeError::ShutdownTimeout)
                    ));
                    assert!(
                        server.task.is_some(),
                        "task handle should be returned owned"
                    );
                    *server
                }
                other => panic!("expected unconfirmed shutdown, got: {other}"),
            };

            // Release the task and retry shutdown; it should now terminate.
            release.store(true, Ordering::SeqCst);
            server
                .shutdown_with_timeout(Duration::from_secs(2))
                .await
                .expect("released task should terminate and allow retry");
        });
    }
}
