//! Tauri 2 desktop POC that hosts a Laravel Rust server on loopback.

use std::error::Error;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use laravel_rust_tauri_poc::navigation::is_allowed_navigation;
use laravel_rust_tauri_poc::server::{BoundLoopback, StartedPoc, start_server, wait_for_ready};
use serde_json::Value;
use tauri::webview::NewWindowResponse;
use tauri::{RunEvent, WebviewUrl, WebviewWindowBuilder};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(10);
const SMOKE_REPORT_TIMEOUT: Duration = Duration::from_secs(15);
const SMOKE_ENV: &str = "LARAVEL_RUST_POC_SMOKE";

fn main() {
    match run() {
        Ok(exit_code) => std::process::exit(exit_code),
        Err(error) => {
            eprintln!("POC failed: {error}");
            std::process::exit(1);
        }
    }
}

fn run() -> Result<i32, Box<dyn Error>> {
    let bound = BoundLoopback::bind()?;
    let origin = bound.origin().clone();
    let base_url = bound.base_url().to_owned();
    eprintln!("POC server origin: {base_url}");

    let StartedPoc {
        server,
        mut reports,
    } = tauri::async_runtime::block_on(async {
        let started = start_server(bound).await?;
        wait_for_ready(started.server.origin(), STARTUP_TIMEOUT).await?;
        Ok::<_, Box<dyn Error>>(started)
    })?;

    let smoke = std::env::var_os(SMOKE_ENV).is_some();
    let report_received = Arc::new(AtomicBool::new(false));
    let report_received_setup = Arc::clone(&report_received);

    let entry_url = if smoke {
        let mut url = origin.clone();
        url.set_query(Some("smoke=1"));
        url
    } else {
        origin.clone()
    };

    let built = tauri::Builder::default()
        .setup(move |app| {
            let navigation_origin = origin.clone();
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(entry_url))
                .title("Laravel Rust + Tauri POC")
                .inner_size(900.0, 600.0)
                .on_navigation(move |url| is_allowed_navigation(&navigation_origin, url))
                .on_new_window(|_, _| NewWindowResponse::Deny)
                .build()?;

            if smoke {
                let app_handle = app.handle().clone();
                let received = Arc::clone(&report_received_setup);
                tauri::async_runtime::spawn(async move {
                    let report =
                        match tokio::time::timeout(SMOKE_REPORT_TIMEOUT, reports.recv()).await {
                            Ok(Some(report)) => report,
                            Ok(None) => {
                                eprintln!("POC_SMOKE_ERROR=WebView report channel closed");
                                Value::Null
                            }
                            Err(_) => {
                                eprintln!("POC_SMOKE_ERROR=timed out waiting for WebView report");
                                Value::Null
                            }
                        };

                    if smoke_report_passed(&report) {
                        received.store(true, Ordering::SeqCst);
                        println!("POC_SMOKE_REPORT={report}");
                        app_handle.exit(0);
                    } else {
                        eprintln!("POC_SMOKE_REPORT={report}");
                        app_handle.exit(3);
                    }
                });
            }

            Ok(())
        })
        .build(tauri::generate_context!());

    let app = match built {
        Ok(app) => app,
        Err(error) => {
            let _ = tauri::async_runtime::block_on(server.shutdown());
            return Err(error.into());
        }
    };

    let exit_code = app.run_return(|_handle, event| {
        if let RunEvent::ExitRequested { .. } = event {
            eprintln!("POC event loop requested exit");
        }
    });

    tauri::async_runtime::block_on(server.shutdown())?;
    eprintln!("POC server shut down gracefully");

    if smoke && !report_received.load(Ordering::SeqCst) {
        eprintln!("POC_SMOKE_ERROR=WebView smoke report was not received");
        return Ok(if exit_code == 0 { 3 } else { exit_code });
    }

    Ok(exit_code)
}

fn smoke_report_passed(report: &Value) -> bool {
    report.get("ok").and_then(Value::as_bool) == Some(true)
        && report.get("tauriGlobal").and_then(Value::as_str) == Some("undefined")
        && report
            .get("ipcProbe")
            .and_then(Value::as_str)
            .is_some_and(|probe| probe.starts_with("denied:"))
}

#[cfg(test)]
mod tests {
    use super::smoke_report_passed;
    use serde_json::json;

    #[test]
    fn smoke_report_requires_an_explicit_ipc_denial() {
        let valid = json!({
            "ok": true,
            "tauriGlobal": "undefined",
            "ipcProbe": "denied: window.get_all_windows not allowed"
        });
        assert!(smoke_report_passed(&valid));

        for invalid in [
            json!({ "ok": true, "tauriGlobal": "undefined" }),
            json!({ "ok": true, "tauriGlobal": "undefined", "ipcProbe": "allowed" }),
            json!({ "ok": true, "tauriGlobal": "undefined", "ipcProbe": "missing: unavailable" }),
            json!({ "ok": false, "tauriGlobal": "undefined", "ipcProbe": "denied: nope" }),
            json!({ "ok": true, "tauriGlobal": "object", "ipcProbe": "denied: nope" }),
        ] {
            assert!(!smoke_report_passed(&invalid), "unexpected pass: {invalid}");
        }
    }
}
