//! Desktop server startup and task ownership.

use std::future::Future;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};

use laravel::Application;
use laravel::config::Config;
use laravel::foundation::LoggingError;
use laravel::routing::Routing;
use tokio::net::TcpListener;
use url::Url;

use crate::config::DesktopConfig;
use crate::error::{BootError, DesktopError, RuntimeError};
use crate::listener::BoundLoopback;

type RoutingCallback = Box<dyn FnOnce(&mut Routing, &Config) + Send + 'static>;

static START_GATE: AtomicBool = AtomicBool::new(false);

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
    /// local endpoint. Startup does not poll `/up` or wait for readiness, and
    /// bounded graceful shutdown is deferred to a later lifecycle PR.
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

        let task = spawn_guarded_task(log_guard, async move {
            laravel::axum::serve(listener, router).await
        });

        Ok(ServerHandle {
            addr,
            base_url,
            origin,
            task: Some(task),
        })
    }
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
/// Bounded graceful shutdown is deferred to a later lifecycle PR. Dropping the
/// handle only requests task cancellation through `abort()`; it cannot await
/// or confirm termination.
#[derive(Debug)]
pub struct ServerHandle {
    addr: SocketAddr,
    base_url: String,
    origin: Url,
    task: Option<tauri::async_runtime::JoinHandle<std::io::Result<()>>>,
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
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::mpsc::{self, SyncSender, TryRecvError};
    use std::time::Duration;

    use url::Url;

    use super::{DesktopServer, ServerHandle, spawn_guarded_task};
    use crate::config::DesktopConfig;
    use crate::error::DesktopError;

    fn test_handle(task: tauri::async_runtime::JoinHandle<io::Result<()>>) -> ServerHandle {
        let addr = SocketAddr::from(([127, 0, 0, 1], 0));
        let base_url = format!("http://{addr}");
        let origin = Url::parse(&base_url).expect("origin URL");

        ServerHandle {
            addr,
            base_url,
            origin,
            task: Some(task),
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
}
