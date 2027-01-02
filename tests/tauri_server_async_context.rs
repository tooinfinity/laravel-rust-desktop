mod common;

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::time::Duration;

use laravel_rust_desktop::{DesktopConfig, DesktopServer, TauriServer};

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else {
        String::from("<non-string panic>")
    }
}

fn config(root: &std::path::Path) -> DesktopConfig {
    DesktopConfig {
        app_base_path: root.to_path_buf(),
        extra_env: Vec::new(),
        database_env: Vec::new(),
    }
}

#[test]
fn blocking_methods_panic_inside_an_active_async_context() {
    let (_temp, root) = common::app_root();

    let start_panic = catch_unwind(AssertUnwindSafe(|| {
        tauri::async_runtime::block_on(async {
            let _ = TauriServer::start(
                DesktopServer::new(config(&root)),
                Duration::from_millis(100),
            );
        });
    }))
    .expect_err("TauriServer::start must panic inside an active async context");
    assert!(
        panic_message(start_panic).contains("Cannot start a runtime from within a runtime"),
        "unexpected panic message"
    );

    // The panicking call must not have polled the start future or consumed the
    // process-wide start gate, so a synchronous start still succeeds.
    let server = TauriServer::start(DesktopServer::new(config(&root)), Duration::from_secs(10))
        .expect("synchronous start succeeds after the rejected async-context call");

    let shutdown_panic = catch_unwind(AssertUnwindSafe(|| {
        tauri::async_runtime::block_on(async move {
            let _ = server.shutdown();
        });
    }))
    .expect_err("TauriServer::shutdown must panic inside an active async context");
    assert!(
        panic_message(shutdown_panic).contains("Cannot start a runtime from within a runtime"),
        "unexpected panic message"
    );
}
