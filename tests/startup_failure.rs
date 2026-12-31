mod common;

use laravel::foundation::StartupError;
use laravel_rust_desktop::{DesktopConfig, DesktopError, DesktopServer};

async fn conflicting_health_route() -> &'static str {
    "application route that hides /up"
}

#[test]
fn construction_failure_is_typed_and_keeps_the_start_gate_consumed() {
    let (_temp, root) = common::app_root();
    let config = DesktopConfig {
        app_base_path: root,
        extra_env: Vec::new(),
        database_env: Vec::new(),
    };
    let second_config = config.clone();

    tauri::async_runtime::block_on(async move {
        let error = DesktopServer::new(config)
            .with_routing(|routing, _| {
                routing.routes(|router| {
                    router.get("/up", conflicting_health_route);
                });
            })
            .start()
            .await
            .expect_err("a route hiding /up must fail application construction");

        match error {
            DesktopError::Construct(StartupError::Routes(problems)) => {
                assert!(
                    problems.iter().any(|problem| problem.contains("/up")),
                    "expected route conflict to mention /up: {problems:?}"
                );
            }
            other => panic!("expected typed construction error, got {other:?}"),
        }

        let second_error = DesktopServer::new(second_config)
            .start()
            .await
            .expect_err("failed startup still consumes the process start gate");
        assert!(matches!(second_error, DesktopError::AlreadyStarted));
    });
}
