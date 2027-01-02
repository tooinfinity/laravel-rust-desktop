//! Blocking Tauri lifecycle facade over the async server core.
//!
//! [`TauriServer`] adapts [`DesktopServer::start`], [`wait_for_ready`], and
//! [`ServerHandle::shutdown`] for synchronous Tauri lifecycle locations:
//! synchronous `main`, Tauri's `setup` callback reached through
//! [`tauri::App::run_return`], and code after `run_return` returns.
//!
//! The facade drives the existing async APIs with
//! `tauri::async_runtime::block_on` on Tauri's global runtime. It does not
//! create a second runtime or worker thread.
//!
//! # Recommended integration: start before building Tauri
//!
//! The pre-start pattern has the fewest lifecycle paths:
//!
//! 1. Resolve and prepare the Laravel runtime root and per-user data directory.
//! 2. Construct [`DesktopConfig`](crate::DesktopConfig) and call
//!    [`TauriServer::start`] from synchronous `main`.
//! 3. Publish the read-only origin to the Tauri application and run its event
//!    loop with [`tauri::App::run_return`].
//! 4. Call [`TauriServer::shutdown`] after `run_return` returns and handle all
//!    three shutdown outcomes explicitly.
//!
//! Because the server is already ready before Tauri builds its windows, no
//! WebView can load the origin before the server is serving.
//!
//! # Alternative integration: start inside Tauri `setup`
//!
//! An application that needs Tauri's path resolver may build Tauri first and
//! call [`TauriServer::start`] from its synchronous `setup` callback. In that
//! pattern:
//!
//! - Complete all fallible path resolution and preparation before starting
//!   the server.
//! - Tauri creates configuration-declared windows **before** invoking `setup`,
//!   so those windows must not load the Laravel origin. Create the WebView
//!   after the server is ready.
//! - Tauri panics when `setup` returns `Err`. A setup failure after the server
//!   starts must explicitly shut the server down before returning an error.
//! - Store the owning [`TauriServer`] in application-owned state that outlives
//!   `setup` (for example, an `Arc<Mutex<Option<TauriServer>>>`), and call
//!   [`TauriServer::shutdown`] after `run_return` returns.
//!
//! This pattern is validated with Tauri's mock runtime and on Linux/Xvfb;
//! Windows and macOS real-event-loop validation remains an explicit release
//! risk.
//!
//! # Cleanup is application-controlled
//!
//! The facade does not install an event-loop hook or intercept process exit.
//! It attempts cleanup only when startup fails after the server was created.
//! After successful startup, shutdown happens only when the application calls
//! [`TauriServer::shutdown`] after `run_return` returns. Tauri restart paths,
//! `App::run`, abrupt process exits, signals, and panics do not return through
//! the normal post-`run_return` path. Dropping the facade falls back to
//! `ServerHandle`'s abort-only `Drop` behavior and cannot confirm termination.
//!
//! The facade is lifecycle glue only. It does not create or secure a WebView,
//! restrict navigation, deny popups, configure Tauri IPC or CSP, authenticate
//! callers, or secure loopback HTTP.

use std::fmt;
use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use url::Url;

use crate::error::{DesktopError, ShutdownError};
use crate::server::{DesktopServer, ServerHandle, wait_for_ready};

/// Blocking Tauri lifecycle adapter around a running desktop server.
///
/// [`TauriServer::start`] starts and awaits readiness of the server, retaining
/// the resulting [`ServerHandle`]. [`TauriServer::shutdown`] consumes the
/// facade and performs the core's bounded shutdown.
///
/// This facade is intended for synchronous lifecycle contexts only. See the
/// [module documentation](self) for the recommended pre-start pattern and the
/// `setup` alternative.
///
/// Dropping a live `TauriServer` falls back to [`ServerHandle`]'s abort-only
/// `Drop` behavior: it requests task cancellation but does not await or confirm
/// termination. Call [`TauriServer::shutdown`] on normal exit.
#[must_use = "call TauriServer::shutdown() after the Tauri event loop exits"]
#[derive(Debug)]
pub struct TauriServer {
    handle: ServerHandle,
}

impl TauriServer {
    /// Starts the server, waits for readiness within `readiness_timeout`, and
    /// returns the running server.
    ///
    /// This method runs [`DesktopServer::start`] and then
    /// [`wait_for_ready`] with `tauri::async_runtime::block_on` on Tauri's
    /// global runtime. If readiness fails, it runs
    /// [`ServerHandle::shutdown`] before returning
    /// [`TauriStartError::Readiness`], so the live handle is not merely
    /// dropped. The cleanup result is preserved in the error, including a
    /// [`ShutdownError::Unconfirmed`] that still owns the server handle.
    ///
    /// Prefer calling this before building the Tauri application. When using
    /// this method from `setup`, complete fallible preparation first and
    /// explicitly shut the server down on any later setup failure; see the
    /// [module documentation](self).
    ///
    /// The call may block for `readiness_timeout` plus up to
    /// `2 * SHUTDOWN_TIMEOUT` if readiness fails and cleanup runs.
    ///
    /// # Errors
    ///
    /// - [`TauriStartError::Start`] if [`DesktopServer::start`] fails; no
    ///   server handle exists in that case.
    /// - [`TauriStartError::Readiness`] if readiness fails; the error contains
    ///   the readiness error and the result of the mandatory shutdown attempt.
    ///
    /// # Panics
    ///
    /// Panics if called from an active Tokio runtime context, such as inside
    /// an async task or a `#[tokio::main]` entry point, because blocking on
    /// Tauri's runtime from within a runtime is not allowed. Tauri's `setup`
    /// callback is safe only when the event loop is run from a synchronous
    /// entry point via [`tauri::App::run_return`]. Async callers must use
    /// [`DesktopServer::start`] and [`wait_for_ready`] directly instead.
    #[track_caller]
    pub fn start(
        server: DesktopServer,
        readiness_timeout: Duration,
    ) -> Result<Self, TauriStartError> {
        let handle =
            tauri::async_runtime::block_on(server.start()).map_err(TauriStartError::Start)?;

        match tauri::async_runtime::block_on(wait_for_ready(handle.origin(), readiness_timeout)) {
            Ok(()) => Ok(Self { handle }),
            Err(error) => {
                let cleanup = tauri::async_runtime::block_on(handle.shutdown());
                Err(TauriStartError::Readiness { error, cleanup })
            }
        }
    }

    /// Returns the actual bound `127.0.0.1` socket address.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.handle.addr()
    }

    /// Returns the actual loopback base URL, such as `http://127.0.0.1:43123`.
    #[must_use]
    pub fn base_url(&self) -> &str {
        self.handle.base_url()
    }

    /// Returns the parsed loopback origin URL.
    #[must_use]
    pub fn origin(&self) -> &Url {
        self.handle.origin()
    }

    /// Consumes the facade and blocks on [`ServerHandle::shutdown`].
    ///
    /// The core's [`ShutdownError`] is returned unchanged:
    ///
    /// - `Ok(())`: termination was confirmed.
    /// - `Err(ShutdownError::Server(error))`: termination was confirmed but
    ///   the server reported an error; report it and do not exit successfully.
    /// - `Err(ShutdownError::Unconfirmed { error, server })`: termination could
    ///   not be confirmed; the error still owns the server handle. Retry
    ///   shutdown or retain the handle until a deliberate nonzero process
    ///   termination. Do not discard it silently.
    ///
    /// Call this after [`tauri::App::run_return`] returns. It is not invoked
    /// automatically, and Tauri restart paths, `App::run`, abrupt exits,
    /// signals, and panics do not return to the normal post-run path.
    ///
    /// # Errors
    ///
    /// Returns the core [`ShutdownError`] describing confirmed server errors
    /// or unconfirmed termination. The facade does not retry automatically.
    ///
    /// # Panics
    ///
    /// Panics if called from an active Tokio runtime context, such as inside
    /// an async task or a `#[tokio::main]` entry point. Async callers must use
    /// [`ServerHandle::shutdown`] directly instead.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use laravel_rust_desktop::{ShutdownError, TauriServer};
    ///
    /// fn exit_after_shutdown(server: TauriServer, tauri_exit_code: i32) -> ! {
    ///     let failure_code = if tauri_exit_code == 0 {
    ///         1
    ///     } else {
    ///         tauri_exit_code
    ///     };
    ///
    ///     match server.shutdown() {
    ///         Ok(()) => std::process::exit(tauri_exit_code),
    ///         Err(ShutdownError::Server(error)) => {
    ///             eprintln!("server shutdown failed: {error}");
    ///             std::process::exit(failure_code);
    ///         }
    ///         Err(ShutdownError::Unconfirmed { error, server }) => {
    ///             eprintln!("server shutdown could not be confirmed: {error}");
    ///             // Retry with tauri::async_runtime::block_on(server.shutdown())
    ///             // from a synchronous context, or retain until a deliberate
    ///             // nonzero process termination.
    ///             std::mem::forget(server);
    ///             std::process::exit(failure_code);
    ///         }
    ///     }
    /// }
    /// ```
    #[track_caller]
    pub fn shutdown(self) -> Result<(), ShutdownError> {
        tauri::async_runtime::block_on(self.handle.shutdown())
    }
}

/// Failure returned by [`TauriServer::start`].
#[derive(Debug)]
#[non_exhaustive]
pub enum TauriStartError {
    /// [`DesktopServer::start`] failed before a server handle existed.
    Start(DesktopError),
    /// The server started, but readiness failed.
    ///
    /// The helper attempted shutdown before returning. `cleanup` is that
    /// mandatory shutdown result:
    ///
    /// - `Ok(())`: termination was confirmed.
    /// - `Err(ShutdownError::Server(error))`: termination was confirmed, but
    ///   the server reported an error.
    /// - `Err(ShutdownError::Unconfirmed { error, server })`: termination was
    ///   not confirmed and the error still owns the server handle. Retry
    ///   shutdown or retain the handle until a deliberate nonzero process
    ///   termination.
    Readiness {
        /// The readiness error returned by [`wait_for_ready`].
        error: io::Error,
        /// The result of the shutdown attempt required after readiness failed.
        cleanup: Result<(), ShutdownError>,
    },
}

impl fmt::Display for TauriStartError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Start(error) => write!(f, "failed to start desktop server: {error}"),
            Self::Readiness { error, cleanup } => match cleanup {
                Ok(()) => write!(f, "desktop server did not become ready: {error}"),
                Err(shutdown) => write!(
                    f,
                    "desktop server did not become ready: {error}; shutdown cleanup also failed: {shutdown}"
                ),
            },
        }
    }
}

impl std::error::Error for TauriStartError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Start(error) => Some(error),
            Self::Readiness { error, .. } => Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;

    use super::TauriStartError;
    use crate::error::{DesktopError, RuntimeError, ShutdownError};

    fn assert_send<T: Send>() {}

    #[test]
    fn facade_and_start_error_are_send_for_setup_state() {
        assert_send::<super::TauriServer>();
        assert_send::<TauriStartError>();
    }

    #[test]
    fn start_error_preserves_its_source_and_message() {
        let error = TauriStartError::Start(DesktopError::AlreadyStarted);

        assert_eq!(
            error.to_string(),
            "failed to start desktop server: a desktop server has already been started in this process"
        );
        assert!(matches!(
            std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<DesktopError>()),
            Some(DesktopError::AlreadyStarted)
        ));
    }

    #[test]
    fn readiness_error_reports_confirmed_cleanup() {
        let error = TauriStartError::Readiness {
            error: io::Error::new(io::ErrorKind::TimedOut, "not ready"),
            cleanup: Ok(()),
        };

        assert_eq!(
            error.to_string(),
            "desktop server did not become ready: not ready"
        );
        assert_eq!(
            std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<io::Error>())
                .map(io::Error::kind),
            Some(io::ErrorKind::TimedOut)
        );
    }

    #[test]
    fn readiness_error_preserves_cleanup_failure_in_message() {
        let error = TauriStartError::Readiness {
            error: io::Error::new(io::ErrorKind::TimedOut, "not ready"),
            cleanup: Err(ShutdownError::Server(DesktopError::Runtime(
                RuntimeError::ShutdownTimeout,
            ))),
        };

        let message = error.to_string();
        assert!(message.contains("desktop server did not become ready: not ready"));
        assert!(message.contains("shutdown cleanup also failed"));
        assert!(message.contains("did not terminate within the shutdown deadline"));
        assert_eq!(
            std::error::Error::source(&error)
                .and_then(|source| source.downcast_ref::<io::Error>())
                .map(io::Error::kind),
            Some(io::ErrorKind::TimedOut)
        );
    }
}
