mod common;

use std::io;
use std::time::{Duration, Instant};

use laravel_rust_desktop::{DesktopConfig, DesktopServer, wait_for_ready};
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use url::Url;

#[test]
fn readiness_succeeds_after_startup() {
    tauri::async_runtime::block_on(async {
        let (_temp, root) = common::app_root();
        let config = DesktopConfig {
            app_base_path: root,
            extra_env: Vec::new(),
            database_env: Vec::new(),
        };

        let server = DesktopServer::new(config)
            .start()
            .await
            .expect("server starts");

        wait_for_ready(server.origin(), Duration::from_secs(10))
            .await
            .expect("server should be ready");

        let health = common::http_get(server.addr(), "/up");
        assert_eq!(common::status_line(&health), "HTTP/1.1 200 OK");

        drop(server);
    });
}

async fn assert_invalid_origin(origin: &Url) {
    let error = wait_for_ready(origin, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn readiness_times_out_when_server_never_answers() {
    tauri::async_runtime::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let origin = Url::parse(&format!("http://{addr}")).expect("origin");

        // Accept connections but never respond, stalling each probe.
        let stalling = tauri::async_runtime::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let _ = tokio::time::sleep(Duration::from_secs(60)).await;
                let _ = stream.shutdown().await;
            }
        });

        let started = Instant::now();
        let error = wait_for_ready(&origin, Duration::from_millis(150))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() >= Duration::from_millis(120));

        stalling.abort();
    });
}

#[test]
fn readiness_succeeds_from_headers_while_connection_stays_open() {
    tauri::async_runtime::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let origin = Url::parse(&format!("http://{addr}")).expect("origin");

        // Send complete HTTP 200 headers, then keep the connection open
        // without sending the body or closing.
        let holder = tauri::async_runtime::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = AsyncWriteExt::write_all(
                    &mut stream,
                    b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n",
                )
                .await;
                let _ = AsyncWriteExt::flush(&mut stream).await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });

        wait_for_ready(&origin, Duration::from_millis(500))
            .await
            .expect("complete HTTP 200 headers should establish readiness");

        holder.abort();
    });
}

#[test]
fn readiness_fails_on_non_200_response() {
    tauri::async_runtime::block_on(async {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let origin = Url::parse(&format!("http://{addr}")).expect("origin");

        // Answer every request with HTTP 500; readiness must not succeed.
        let _server = tauri::async_runtime::spawn(async move {
            loop {
                if let Ok((mut stream, _)) = listener.accept().await {
                    let _ = AsyncWriteExt::write_all(
                        &mut stream,
                        b"HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\n\r\n",
                    )
                    .await;
                    let _ = stream.shutdown().await;
                }
            }
        });

        let error = wait_for_ready(&origin, Duration::from_millis(200))
            .await
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    });
}

#[test]
fn readiness_rejects_invalid_origins() {
    tauri::async_runtime::block_on(async {
        assert_invalid_origin(&Url::parse("http://192.168.1.1:8080/").unwrap()).await;
        assert_invalid_origin(&Url::parse("http://127.0.0.1/").unwrap()).await;
        assert_invalid_origin(&Url::parse("http://user:pass@127.0.0.1:8080/").unwrap()).await;
        assert_invalid_origin(&Url::parse("http://127.0.0.1:8080/?x=1").unwrap()).await;
        assert_invalid_origin(&Url::parse("http://127.0.0.1:8080/#f").unwrap()).await;
        assert_invalid_origin(&Url::parse("http://127.0.0.1:8080/health").unwrap()).await;
        assert_invalid_origin(&Url::parse("https://127.0.0.1:8080/").unwrap()).await;
    });
}
