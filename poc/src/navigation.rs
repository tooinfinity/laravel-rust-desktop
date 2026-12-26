//! Navigation restrictions for the loopback-only WebView.

use url::Url;

/// Returns whether the WebView may navigate to `target`.
///
/// Only the exact loopback HTTP origin the Laravel Rust server was bound to
/// is allowed. Credentials in the URL, other ports, other hosts, HTTPS, and
/// non-HTTP schemes are rejected.
pub fn is_allowed_navigation(base: &Url, target: &Url) -> bool {
    if base.scheme() != "http" || base.host_str() != Some("127.0.0.1") {
        return false;
    }

    let Some(base_port) = base.port_or_known_default() else {
        return false;
    };

    target.scheme() == "http"
        && target.host_str() == Some("127.0.0.1")
        && target.port_or_known_default() == Some(base_port)
        && target.username().is_empty()
        && target.password().is_none()
}

#[cfg(test)]
mod tests {
    use super::is_allowed_navigation;
    use url::Url;

    #[test]
    fn only_the_exact_loopback_origin_is_allowed() {
        let base = Url::parse("http://127.0.0.1:38471").unwrap();

        assert!(is_allowed_navigation(
            &base,
            &Url::parse("http://127.0.0.1:38471").unwrap()
        ));
        assert!(is_allowed_navigation(
            &base,
            &Url::parse("http://127.0.0.1:38471/api/poc?smoke=1#result").unwrap()
        ));

        for denied in [
            "http://127.0.0.1:38472/",
            "http://localhost:38471/",
            "https://127.0.0.1:38471/",
            "http://127.0.0.1.evil.example:38471/",
            "http://user@127.0.0.1:38471/",
            "http://user:pass@127.0.0.1:38471/",
            "http://127.0.0.1/",
            "file:///etc/passwd",
            "tauri://localhost/",
            "about:blank",
        ] {
            assert!(
                !is_allowed_navigation(&base, &Url::parse(denied).unwrap()),
                "expected navigation to {denied} to be denied"
            );
        }
    }
}
