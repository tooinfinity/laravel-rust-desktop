#![allow(dead_code)]

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::time::Duration;

use tempfile::TempDir;

/// Creates a temporary Laravel runtime root with the required directories.
pub fn app_root() -> (TempDir, PathBuf) {
    let temp = tempfile::tempdir().expect("temporary directory");
    for name in ["public", "resources", "storage"] {
        fs::create_dir(temp.path().join(name)).expect("runtime directory");
    }
    let root = temp.path().canonicalize().expect("canonical app root");
    (temp, root)
}

/// Sends one HTTP/1.1 GET request over a real TCP connection and reads the
/// complete response.
pub fn http_get(addr: SocketAddr, path: &str) -> String {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))
        .expect("connect to desktop server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("set read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .expect("set write timeout");

    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n"
    )
    .expect("write request");
    stream.flush().expect("flush request");

    let mut response = String::new();
    stream
        .read_to_string(&mut response)
        .expect("read complete response");
    response
}

pub fn status_line(response: &str) -> &str {
    response.lines().next().unwrap_or("")
}

pub fn response_body(response: &str) -> &str {
    response.split_once("\r\n\r\n").map_or("", |(_, body)| body)
}
