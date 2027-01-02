mod common;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use laravel_rust_desktop::{DesktopConfig, DesktopServer, TauriServer};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder};

#[test]
fn setup_can_start_and_retain_the_server_across_run_return() {
    let (_temp, root) = common::app_root();
    let slot: Arc<Mutex<Option<TauriServer>>> = Arc::new(Mutex::new(None));
    let setup_slot = Arc::clone(&slot);

    let app = tauri::test::mock_builder()
        .setup(move |app| {
            let config = DesktopConfig {
                app_base_path: root.clone(),
                extra_env: Vec::new(),
                database_env: Vec::new(),
            };

            let server = TauriServer::start(DesktopServer::new(config), Duration::from_secs(10))
                .map_err(|error| -> Box<dyn std::error::Error> { Box::new(error) })?;

            *setup_slot.lock().expect("server slot") = Some(server);
            WebviewWindowBuilder::new(app, "main", WebviewUrl::default()).build()?;
            Ok(())
        })
        .build(tauri::test::mock_context(tauri::test::noop_assets()))
        .expect("build mock Tauri application");

    let exit_code = app.run_return(|handle, event| {
        if matches!(event, RunEvent::Ready) {
            if let Some(window) = handle.get_webview_window("main") {
                let _ = window.close();
            }
        }
    });
    assert_eq!(exit_code, 0);

    let server = slot
        .lock()
        .expect("server slot")
        .take()
        .expect("setup stored the running server");

    let health = common::http_get(server.addr(), "/up");
    assert_eq!(common::status_line(&health), "HTTP/1.1 200 OK");

    server.shutdown().expect("post-run shutdown confirmed");
}
