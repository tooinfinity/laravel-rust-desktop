mod common;

use std::net::{IpAddr, Ipv4Addr, TcpStream};
use std::time::Duration;

use laravel_rust_desktop::{DesktopConfig, DesktopServer, TauriServer};
use url::Url;

#[test]
fn starts_serves_and_shuts_down_through_the_blocking_facade() {
    let (_temp, root) = common::app_root();
    let config = DesktopConfig {
        app_base_path: root,
        extra_env: Vec::new(),
        database_env: Vec::new(),
    };

    let server = TauriServer::start(DesktopServer::new(config), Duration::from_secs(10))
        .expect("Tauri lifecycle facade starts and becomes ready");

    assert_eq!(server.addr().ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
    assert_ne!(server.addr().port(), 0);
    assert_eq!(server.base_url(), format!("http://{}", server.addr()));
    assert_eq!(
        server.origin(),
        &Url::parse(server.base_url()).expect("valid bound URL")
    );

    let health = common::http_get(server.addr(), "/up");
    assert_eq!(common::status_line(&health), "HTTP/1.1 200 OK");

    let addr = server.addr();
    server.shutdown().expect("shutdown confirmed");

    let after = TcpStream::connect_timeout(&addr, Duration::from_millis(250));
    assert!(
        after.is_err(),
        "closed listener should refuse new connections after confirmed shutdown"
    );
}
