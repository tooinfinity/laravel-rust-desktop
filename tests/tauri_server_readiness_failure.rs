mod common;

use std::io;
use std::time::Duration;

use laravel_rust_desktop::{DesktopConfig, DesktopServer, TauriServer, TauriStartError};

#[test]
fn readiness_timeout_attempts_confirmed_shutdown_before_returning() {
    let (_temp, root) = common::app_root();
    let config = DesktopConfig {
        app_base_path: root,
        extra_env: Vec::new(),
        database_env: Vec::new(),
    };

    let error = TauriServer::start(DesktopServer::new(config), Duration::ZERO)
        .expect_err("zero readiness timeout must fail readiness");

    match error {
        TauriStartError::Readiness { error, cleanup } => {
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert!(
                cleanup.is_ok(),
                "readiness failure must confirm server shutdown: {cleanup:?}"
            );
        }
        other => panic!("expected readiness failure, got: {other:?}"),
    }
}
