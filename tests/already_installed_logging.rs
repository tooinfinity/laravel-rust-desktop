mod common;

use laravel::Application;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel_rust_desktop::{DesktopConfig, DesktopServer};

#[test]
fn starts_when_an_external_logging_subscriber_is_already_installed() {
    let (_temp, root) = common::app_root();
    let app_key = Encrypter::generate_key(Cipher::Aes256Cbc);
    let env = Env::from_iter([
        ("APP_BASE_PATH", root.to_str().expect("UTF-8 app root")),
        ("APP_ENV", "production"),
        ("APP_DEBUG", "false"),
        ("APP_KEY", app_key.as_str()),
        ("APP_URL", "http://127.0.0.1:1"),
        ("CACHE_STORE", "memory"),
        ("SESSION_DRIVER", "memory"),
        ("QUEUE_CONNECTION", "sync"),
        ("LOG_CHANNEL", "stderr"),
        ("LOG_LEVEL", "warn"),
    ]);
    let external_app = Application::configure()
        .replace_env(env)
        .try_create()
        .expect("external application");
    let external_guard = external_app
        .init_logging()
        .expect("install external process-global logging subscriber");

    let config = DesktopConfig {
        app_base_path: root,
        extra_env: Vec::new(),
        database_env: Vec::new(),
    };

    tauri::async_runtime::block_on(async move {
        let server = DesktopServer::new(config)
            .start()
            .await
            .expect("AlreadyInstalled logging must be accepted");

        let health = common::http_get(server.addr(), "/up");
        assert_eq!(common::status_line(&health), "HTTP/1.1 200 OK");

        server.shutdown().await.expect("graceful shutdown");
        drop(external_guard);
    });
}
