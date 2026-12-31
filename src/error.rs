//! Typed error taxonomy for desktop server startup and runtime failures.

use std::fmt;
use std::io;
use std::path::PathBuf;

use laravel::foundation::{LoggingError, StartupError};

use crate::server::ServerHandle;

/// A problem with the caller-supplied [`DesktopConfig`](crate::DesktopConfig).
///
/// Validation errors identify configuration keys and paths, but never include
/// environment values, which may contain database credentials.
#[derive(Debug)]
#[non_exhaustive]
pub enum ConfigError {
    /// The configured application base path is not absolute.
    BasePathNotAbsolute(PathBuf),
    /// The application base path could not be canonicalized.
    BasePathCanonicalize {
        /// The path supplied in the configuration.
        path: PathBuf,
        /// The underlying filesystem error.
        source: io::Error,
    },
    /// The canonical application base path is not a directory.
    BasePathNotDirectory(PathBuf),
    /// The canonical application base path cannot be represented as UTF-8 for `APP_BASE_PATH`.
    BasePathNotUtf8(PathBuf),
    /// One of Laravel's required runtime directories is missing.
    MissingRuntimeDirectory {
        /// The required directory name: `public`, `resources`, or `storage`.
        name: &'static str,
        /// The expected directory path.
        path: PathBuf,
    },
    /// One of Laravel's required runtime paths exists but is not a directory.
    RuntimeDirectoryNotDirectory {
        /// The required directory name: `public`, `resources`, or `storage`.
        name: &'static str,
        /// The path that is not a directory.
        path: PathBuf,
    },
    /// A required runtime directory could not be inspected.
    RuntimeDirectoryMetadata {
        /// The required directory name: `public`, `resources`, or `storage`.
        name: &'static str,
        /// The path that could not be inspected.
        path: PathBuf,
        /// The underlying filesystem error.
        source: io::Error,
    },
    /// A key in `extra_env` is not on the reviewed allowlist.
    DisallowedExtraEnvKey(String),
    /// A key in `database_env` is not on the reviewed allowlist.
    DisallowedDatabaseEnvKey(String),
    /// A key is listed more than once in an environment allowlist.
    DuplicateEnvKey {
        /// The configuration field containing the duplicate: `extra_env` or `database_env`.
        field: &'static str,
        /// The duplicated key.
        key: String,
    },
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BasePathNotAbsolute(path) => {
                write!(
                    f,
                    "application base path must be absolute: {}",
                    path.display()
                )
            }
            Self::BasePathCanonicalize { path, source } => write!(
                f,
                "application base path `{}` could not be resolved: {source}",
                path.display()
            ),
            Self::BasePathNotDirectory(path) => {
                write!(
                    f,
                    "application base path is not a directory: {}",
                    path.display()
                )
            }
            Self::BasePathNotUtf8(path) => {
                write!(
                    f,
                    "application base path is not valid UTF-8: {}",
                    path.display()
                )
            }
            Self::MissingRuntimeDirectory { name, path } => write!(
                f,
                "required Laravel runtime directory `{name}` is missing at {}",
                path.display()
            ),
            Self::RuntimeDirectoryNotDirectory { name, path } => write!(
                f,
                "required Laravel runtime path `{name}` is not a directory at {}",
                path.display()
            ),
            Self::RuntimeDirectoryMetadata { name, path, source } => write!(
                f,
                "required Laravel runtime directory `{name}` at {} could not be inspected: {source}",
                path.display()
            ),
            Self::DisallowedExtraEnvKey(key) => {
                write!(f, "environment key `{key}` is not allowed in `extra_env`")
            }
            Self::DisallowedDatabaseEnvKey(key) => {
                write!(
                    f,
                    "environment key `{key}` is not allowed in `database_env`"
                )
            }
            Self::DuplicateEnvKey { field, key } => {
                write!(
                    f,
                    "environment key `{key}` is listed more than once in `{field}`"
                )
            }
        }
    }
}

impl std::error::Error for ConfigError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::BasePathCanonicalize { source, .. }
            | Self::RuntimeDirectoryMetadata { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// A failure reported by Laravel Rust's application boot step.
///
/// Laravel Rust's [`laravel::Error`] cannot implement [`std::error::Error`]
/// because its blanket `From` conversion conflicts with the standard trait.
/// This wrapper preserves the concrete framework error as well as exposing its
/// immediate standard-error cause through [`std::error::Error::source`].
#[derive(Debug, Clone)]
pub struct BootError(laravel::Error);

impl BootError {
    pub(crate) fn new(error: laravel::Error) -> Self {
        Self(error)
    }

    /// Returns the original Laravel Rust error.
    #[must_use]
    pub fn error(&self) -> &laravel::Error {
        &self.0
    }

    /// Consumes the wrapper and returns the original Laravel Rust error.
    pub fn into_inner(self) -> laravel::Error {
        self.0
    }
}

impl From<laravel::Error> for BootError {
    fn from(error: laravel::Error) -> Self {
        Self::new(error)
    }
}

impl fmt::Display for BootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl std::error::Error for BootError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.0.chain().next()
    }
}

/// A failure after Laravel Rust has booted while preparing or running the HTTP server.
#[derive(Debug)]
#[non_exhaustive]
pub enum RuntimeError {
    /// The bound standard listener could not be adopted by Tauri's Tokio runtime.
    Listener(io::Error),
    /// The Axum server returned an I/O error.
    ///
    /// Reserved for the planned observable task-completion/shutdown lifecycle
    /// API; the current release does not expose the server task's result.
    Serve(io::Error),
    /// The spawned server task failed, panicked, or was cancelled.
    ///
    /// Reserved for the planned observable task-completion/shutdown lifecycle
    /// API; the current release does not expose the server task's result.
    Task(tauri::Error),
    /// The server task did not terminate within the shutdown deadlines.
    ShutdownTimeout,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Listener(error) => {
                write!(
                    f,
                    "failed to adopt loopback listener on Tauri's runtime: {error}"
                )
            }
            Self::Serve(error) => write!(f, "HTTP server failed: {error}"),
            Self::Task(error) => write!(f, "server task failed: {error}"),
            Self::ShutdownTimeout => write!(
                f,
                "server task did not terminate within the shutdown deadline"
            ),
        }
    }
}

impl std::error::Error for RuntimeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Listener(error) | Self::Serve(error) => Some(error),
            Self::Task(error) => Some(error),
            Self::ShutdownTimeout => None,
        }
    }
}

/// Errors returned while validating, starting, or running the desktop server.
#[derive(Debug)]
#[non_exhaustive]
pub enum DesktopError {
    /// The supplied configuration failed validation before any process state was consumed.
    Config(ConfigError),
    /// A valid start was already attempted in this process.
    AlreadyStarted,
    /// Binding the loopback listener failed.
    Bind(io::Error),
    /// Laravel Rust's `try_create()` rejected the application.
    Construct(StartupError),
    /// Laravel Rust's `boot()` failed.
    Boot(BootError),
    /// Laravel Rust's `init_logging()` failed with an error other than `AlreadyInstalled`.
    Logging(LoggingError),
    /// Listener adoption, HTTP serving, or server-task lifecycle failed.
    Runtime(RuntimeError),
}

impl fmt::Display for DesktopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Config(error) => write!(f, "invalid desktop configuration: {error}"),
            Self::AlreadyStarted => {
                f.write_str("a desktop server has already been started in this process")
            }
            Self::Bind(error) => write!(f, "failed to bind loopback listener: {error}"),
            Self::Construct(error) => {
                write!(f, "failed to construct Laravel Rust application: {error}")
            }
            Self::Boot(error) => write!(f, "failed to boot Laravel Rust application: {error}"),
            Self::Logging(error) => {
                write!(f, "failed to initialize Laravel Rust logging: {error}")
            }
            Self::Runtime(error) => write!(f, "desktop server runtime error: {error}"),
        }
    }
}

impl std::error::Error for DesktopError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Config(error) => Some(error),
            Self::AlreadyStarted => None,
            Self::Bind(error) => Some(error),
            Self::Construct(error) => Some(error),
            Self::Boot(error) => Some(error),
            Self::Logging(error) => Some(error),
            Self::Runtime(error) => Some(error),
        }
    }
}

impl From<ConfigError> for DesktopError {
    fn from(error: ConfigError) -> Self {
        Self::Config(error)
    }
}

impl From<BootError> for DesktopError {
    fn from(error: BootError) -> Self {
        Self::Boot(error)
    }
}

impl From<RuntimeError> for DesktopError {
    fn from(error: RuntimeError) -> Self {
        Self::Runtime(error)
    }
}

/// Shutdown outcome reported by [`ServerHandle::shutdown`](crate::server::ServerHandle::shutdown).
#[derive(Debug)]
pub enum ShutdownError {
    /// Termination was confirmed; the server reported an error during shutdown.
    Server(DesktopError),
    /// Both shutdown deadlines elapsed before termination could be confirmed.
    ///
    /// The task may still be running (for example, stuck in non-yielding
    /// synchronous work). The caller still owns the [`ServerHandle`] and must
    /// retain it or retry `shutdown`. Dropping the returned handle requests
    /// cancellation but does not synchronously confirm termination.
    Unconfirmed {
        /// The shutdown error, typically a shutdown timeout.
        error: DesktopError,
        /// The still-owned server handle.
        server: Box<ServerHandle>,
    },
}

impl fmt::Display for ShutdownError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Server(error) => error.fmt(f),
            Self::Unconfirmed { error, .. } => write!(
                f,
                "{error}; server task termination could not be confirmed and the caller still owns the server handle"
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

#[cfg(test)]
mod tests {
    use std::io;

    use laravel::foundation::LoggingError;

    use super::{BootError, ConfigError, DesktopError, RuntimeError};

    #[test]
    fn boot_error_preserves_the_framework_error_and_a_standard_source() {
        let framework = laravel::Error::msg("boot hook failed");
        let error = BootError::new(framework.clone());

        assert_eq!(error.error().to_string(), "boot hook failed");
        assert_eq!(error.to_string(), "boot hook failed");
        assert_eq!(
            std::error::Error::source(&error).map(ToString::to_string),
            Some("boot hook failed".to_owned())
        );
        assert_eq!(error.into_inner().to_string(), framework.to_string());
    }

    #[test]
    fn desktop_error_exposes_typed_sources() {
        let config = DesktopError::from(ConfigError::BasePathNotAbsolute("relative".into()));
        assert!(matches!(
            std::error::Error::source(&config).map(|source| source.to_string()),
            Some(message) if message.contains("must be absolute")
        ));

        let bind = DesktopError::Bind(io::Error::new(io::ErrorKind::AddrInUse, "address in use"));
        let source = std::error::Error::source(&bind)
            .and_then(|source| source.downcast_ref::<io::Error>())
            .expect("bind error retains its io error");
        assert_eq!(source.kind(), io::ErrorKind::AddrInUse);

        let logging = DesktopError::Logging(LoggingError::AlreadyInstalled);
        assert!(std::error::Error::source(&logging).is_some());

        let runtime = DesktopError::from(RuntimeError::Serve(io::Error::other("serve failed")));
        let source = std::error::Error::source(&runtime)
            .and_then(|source| source.downcast_ref::<RuntimeError>())
            .expect("runtime error retains its typed wrapper");
        assert!(matches!(source, RuntimeError::Serve(_)));

        assert!(std::error::Error::source(&DesktopError::AlreadyStarted).is_none());
    }
}
