mod common;

use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use laravel_rust_desktop::{DesktopConfig, DesktopServer, wait_for_ready};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Notify;

async fn http_get(addr: SocketAddr, path: &str) -> io::Result<String> {
    let mut stream = TcpStream::connect(addr).await?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    AsyncWriteExt::write_all(&mut stream, request.as_bytes()).await?;
    AsyncWriteExt::flush(&mut stream).await?;
    let mut response = String::new();
    AsyncReadExt::read_to_string(&mut stream, &mut response).await?;
    Ok(response)
}

#[test]
fn graceful_shutdown_drains_in_flight_request_and_closes_listener() {
    tauri::async_runtime::block_on(async {
        let (_temp, root) = common::app_root();
        let config = DesktopConfig {
            app_base_path: root,
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };

        let handler_started = Arc::new(Notify::new());
        let handler_notify = Arc::clone(&handler_started);
        let server = DesktopServer::new(config)
            .with_routing(move |routing, _| {
                routing.routes(move |router| {
                    let handler_notify = Arc::clone(&handler_notify);
                    router.get("/slow", move || {
                        let handler_notify = Arc::clone(&handler_notify);
                        async move {
                            handler_notify.notify_one();
                            tokio::time::sleep(Duration::from_millis(300)).await;
                            "slow-response"
                        }
                    });
                });
            })
            .start()
            .await
            .expect("server starts");

        let addr = server.addr();
        let origin = server.origin().clone();

        wait_for_ready(&origin, Duration::from_secs(10))
            .await
            .expect("server becomes ready");

        // Fire an in-flight slow request.
        let slow_request = tauri::async_runtime::spawn(async move {
            http_get(addr, "/slow")
                .await
                .expect("slow request completes")
        });

        // Wait until the request has actually entered the slow handler before
        // starting shutdown.
        tokio::time::timeout(Duration::from_secs(5), handler_started.notified())
            .await
            .expect("slow handler should begin before shutdown");

        let shutdown_started = Instant::now();
        let result = server.shutdown().await;
        let shutdown_elapsed = shutdown_started.elapsed();

        assert!(
            result.is_ok(),
            "shutdown should drain and succeed: {result:?}"
        );

        // The in-flight request should complete with 200 and the expected body.
        let response = slow_request.await.expect("request task joined");
        assert!(
            response.contains("200 OK"),
            "in-flight request should complete: {response}"
        );
        assert!(
            response.contains("slow-response"),
            "in-flight request body: {response}"
        );

        // New connections should be refused after shutdown.
        let after = tokio::time::timeout(Duration::from_secs(2), TcpStream::connect(addr)).await;
        assert!(
            !matches!(after, Ok(Ok(_))),
            "closed listener should refuse new connections"
        );

        assert!(
            shutdown_elapsed >= Duration::from_millis(100),
            "shutdown should wait for the in-flight request: {shutdown_elapsed:?}"
        );
    });
}
