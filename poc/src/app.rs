//! Minimal Laravel Rust application served by the POC.

use std::sync::Arc;
use std::time::Duration;

use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::foundation::ApplicationBuilder;
use laravel::http::{IntoResponse, Json, Response};
use laravel::prelude::*;
use laravel::view::Html;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self' data:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

const INDEX_HTML: &str = r#"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>Laravel Rust + Tauri POC</title>
  <script src="/poc.js" defer></script>
</head>
<body>
  <main>
    <h1>Laravel Rust inside Tauri 2</h1>
    <p id="status">Loading response from the local Laravel Rust server...</p>
  </main>
</body>
</html>
"#;

const POC_JS: &str = r#"(() => {
  const status = document.getElementById("status");
  const smoke = new URLSearchParams(location.search).has("smoke");
  const report = {
    ok: false,
    href: location.href,
    title: document.title,
    tauriGlobal: typeof window.__TAURI__,
    tauriInternals: typeof window.__TAURI_INTERNALS__,
  };

  (async () => {
    try {
      const response = await fetch("/api/poc", { headers: { Accept: "application/json" } });
      const payload = await response.json();
      report.httpStatus = response.status;
      report.fetchOk = response.ok && payload.ok === true;
      report.message = payload.message;
      status.textContent = payload.message;
      document.title = "Laravel Rust + Tauri: " + payload.message;
      report.title = document.title;
    } catch (error) {
      report.error = String(error);
      status.textContent = "Request failed: " + report.error;
      document.title = "Laravel Rust + Tauri: failed";
      report.title = document.title;
    }

    if (smoke && window.__TAURI_INTERNALS__ && typeof window.__TAURI_INTERNALS__.invoke === "function") {
      try {
        await window.__TAURI_INTERNALS__.invoke("plugin:window|get_all_windows");
        report.ipcProbe = "allowed";
      } catch (error) {
        report.ipcProbe = "denied: " + String(error);
      }
    }

    report.ok = report.fetchOk === true
      && report.tauriGlobal === "undefined"
      && report.ipcProbe !== "allowed";

    if (smoke) {
      await fetch("/__poc__/report", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(report),
      });
    }
  })();
})();
"#;

/// Configures the POC Laravel Rust application.
///
/// The environment is isolated from the host process so `.env` files or ambient
/// variables cannot accidentally change the POC's security posture. A fresh
/// application key is generated for every application instance.
pub fn configure(base_url: &str, reports: UnboundedSender<Value>) -> ApplicationBuilder {
    let app_key = Encrypter::generate_key(Cipher::Aes256Cbc);
    let env = Env::from_iter([
        ("APP_NAME", "Laravel Rust Tauri POC"),
        ("APP_ENV", "production"),
        ("APP_DEBUG", "false"),
        ("APP_KEY", app_key.as_str()),
        ("APP_URL", base_url),
        ("CACHE_STORE", "memory"),
        ("SESSION_DRIVER", "memory"),
        ("QUEUE_CONNECTION", "sync"),
        ("LOG_CHANNEL", "stderr"),
        ("LOG_LEVEL", "warn"),
    ]);

    let reports = Arc::new(reports);
    Application::configure()
        .replace_env(env)
        .with_routing(move |routing, _| {
            let report_sender = Arc::clone(&reports);
            routing.routes(move |route| {
                route.get("/", index);
                route.get("/poc.js", script);
                route.get("/api/poc", api_poc);
                route.get("/api/slow", slow);
                route.post("/__poc__/report", move |Json(report): Json<Value>| {
                    let report_sender = Arc::clone(&report_sender);
                    async move {
                        let _ = report_sender.send(report);
                        Json(json!({ "received": true }))
                    }
                });
            });
            routing.health("/up");
        })
}

async fn index() -> Response {
    Html::raw(INDEX_HTML)
        .with_header("content-security-policy", CONTENT_SECURITY_POLICY)
        .with_header("cache-control", "no-store")
}

async fn script() -> Response {
    Response::new(POC_JS)
        .with_header("content-type", "text/javascript; charset=utf-8")
        .with_header("cache-control", "no-store")
}

async fn api_poc() -> Json<Value> {
    Json(json!({
        "ok": true,
        "message": "Laravel Rust is serving this page from 127.0.0.1",
        "framework": "laravel-rust 0.6.0",
        "shell": "tauri 2.13.1",
    }))
}

async fn slow() -> Json<Value> {
    tokio::time::sleep(Duration::from_millis(300)).await;
    Json(json!({ "ok": true, "sleptMs": 300 }))
}

#[cfg(test)]
mod tests {
    use super::{CONTENT_SECURITY_POLICY, configure};
    use crate::server::BoundLoopback;
    use laravel::config::app::Environment;
    use tokio::sync::mpsc::unbounded_channel;

    #[test]
    fn configuration_is_production_safe_and_generates_a_fresh_key() {
        let bound = BoundLoopback::bind().unwrap();
        let (tx1, _rx1) = unbounded_channel();
        let app1 = configure(bound.base_url(), tx1).try_create().unwrap();

        assert_eq!(app1.config().app.url, bound.base_url());
        assert!(matches!(app1.config().app.env, Environment::Production));
        assert!(!app1.config().app.debug);
        assert!(app1.encrypter().is_ok());

        let (tx2, _rx2) = unbounded_channel();
        let app2 = configure(bound.base_url(), tx2).try_create().unwrap();
        assert_ne!(
            app1.encrypter().unwrap().key(),
            app2.encrypter().unwrap().key()
        );
        assert_eq!(app1.config().app.url, app2.config().app.url);
        assert!(CONTENT_SECURITY_POLICY.contains("default-src 'self'"));
    }
}
