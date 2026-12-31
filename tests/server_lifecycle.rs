mod common;

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};

use laravel_rust_desktop::{DesktopConfig, DesktopError, DesktopServer};
use url::Url;

async fn hello() -> &'static str {
    "hello-from-laravel-rust-router"
}

#[test]
fn starts_serves_real_requests_and_enforces_the_process_start_gate() {
    let (_temp, root) = common::app_root();
    let config = DesktopConfig {
        app_base_path: root.clone(),
        extra_env: vec![("APP_NAME".to_owned(), "Desktop Lifecycle Test".to_owned())],
        database_env: Vec::new(),
    };
    let second_config = config.clone();
    let observed_app_url = Arc::new(Mutex::new(None::<String>));
    let observed_app_url_in_callback = Arc::clone(&observed_app_url);

    tauri::async_runtime::block_on(async move {
        let server = DesktopServer::new(config)
            .with_routing(move |routing, config| {
                *observed_app_url_in_callback.lock().expect("app url slot") =
                    Some(config.app.url.clone());
                routing.routes(|router| {
                    router.get("/hello", hello);
                });
            })
            .start()
            .await
            .expect("desktop server starts");

        assert_eq!(server.addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(server.addr().port(), 0);
        assert_eq!(server.base_url(), format!("http://{}", server.addr()));
        assert_eq!(
            server.origin(),
            &Url::parse(server.base_url()).expect("valid bound URL")
        );
        assert_eq!(
            observed_app_url.lock().expect("app url slot").as_deref(),
            Some(server.base_url())
        );

        let hello = common::http_get(server.addr(), "/hello");
        assert_eq!(common::status_line(&hello), "HTTP/1.1 200 OK");
        assert_eq!(
            common::response_body(&hello),
            "hello-from-laravel-rust-router"
        );

        let health = common::http_get(server.addr(), "/up");
        assert_eq!(common::status_line(&health), "HTTP/1.1 200 OK");

        server.shutdown().await.expect("graceful shutdown");

        let error = DesktopServer::new(second_config)
            .start()
            .await
            .expect_err("second start in the same process must be rejected");
        assert!(matches!(error, DesktopError::AlreadyStarted));
    });
}
