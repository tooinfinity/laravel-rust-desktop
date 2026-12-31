//! Loopback listener binding and dynamic endpoint derivation.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};

use url::Url;

/// A loopback listener bound before Laravel Rust is configured.
#[derive(Debug)]
pub(crate) struct BoundLoopback {
    pub(crate) listener: StdTcpListener,
    pub(crate) addr: SocketAddr,
    pub(crate) base_url: String,
    pub(crate) origin: Url,
}

impl BoundLoopback {
    /// Binds an ephemeral port on `127.0.0.1` only.
    pub(crate) fn bind() -> io::Result<Self> {
        Self::bind_on(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
    }

    fn bind_on(addr: SocketAddr) -> io::Result<Self> {
        if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "desktop server may only bind 127.0.0.1",
            ));
        }

        let listener = StdTcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let base_url = format!("http://{addr}");
        let origin = Url::parse(&base_url)
            .map_err(|error| io::Error::other(format!("invalid base URL: {error}")))?;

        Ok(Self {
            listener,
            addr,
            base_url,
            origin,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

    use super::BoundLoopback;

    #[test]
    fn binds_an_ephemeral_ipv4_loopback_port_and_derives_urls() {
        let bound = BoundLoopback::bind().expect("bind ephemeral loopback listener");

        assert_eq!(bound.addr.ip(), IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(bound.addr.port(), 0);
        assert_eq!(bound.base_url, format!("http://{}", bound.addr));
        assert_eq!(bound.origin.as_str(), format!("{}/", bound.base_url));
        assert_eq!(bound.origin.scheme(), "http");
        assert_eq!(bound.origin.host_str(), Some("127.0.0.1"));
        assert_eq!(bound.origin.port(), Some(bound.addr.port()));
        assert_eq!(bound.origin.path(), "/");
    }

    #[test]
    fn rejects_non_loopback_and_ipv6_addresses() {
        for addr in [
            SocketAddr::from(([0, 0, 0, 0], 0)),
            SocketAddr::from(([192, 168, 1, 10], 0)),
            SocketAddr::from((Ipv6Addr::LOCALHOST, 0)),
        ] {
            let error = BoundLoopback::bind_on(addr).expect_err("rejected address");
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn reports_address_in_use() {
        let first = BoundLoopback::bind().expect("first listener");
        let error = BoundLoopback::bind_on(first.addr).expect_err("conflicting listener must fail");
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
    }
}
