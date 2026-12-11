//! Opening a service (a notebook, a shared model) in the browser.
//!
//! The agent forwards a port of this computer's loopback to the service; the window asks to
//! open that address. Only `http://127.0.0.1:<port>/…` is accepted, so the window cannot have
//! the system open arbitrary links, files or programs.

use crate::UiError;

/// The address, if it is a loopback HTTP address with an explicit port and nothing else.
fn local_service_url(raw: &str) -> Option<url::Url> {
    let u = url::Url::parse(raw).ok()?;
    let ok = u.scheme() == "http"
        && u.host_str() == Some("127.0.0.1")
        && u.port().is_some()
        && u.username().is_empty()
        && u.password().is_none()
        && raw.len() <= 2048;
    ok.then_some(u)
}

#[tauri::command]
pub fn open_local_url(url: String) -> Result<(), UiError> {
    let u = local_service_url(&url).ok_or_else(|| {
        UiError::new(
            "INVALID",
            "Only a service on this computer can be opened.",
            None,
        )
    })?;
    let started = {
        #[cfg(windows)]
        {
            std::process::Command::new("rundll32")
                .args(["url.dll,FileProtocolHandler", u.as_str()])
                .spawn()
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("open").arg(u.as_str()).spawn()
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            std::process::Command::new("xdg-open")
                .arg(u.as_str())
                .spawn()
        }
    };
    started.map(|_| ()).map_err(|e| {
        UiError::new(
            "UNAVAILABLE",
            format!("Could not open the browser: {e}"),
            None,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::local_service_url;

    #[test]
    fn only_loopback_http_with_a_port() {
        assert!(local_service_url("http://127.0.0.1:52011/lab?token=abc").is_some());
        assert!(local_service_url("http://127.0.0.1:8000/v1").is_some());
        for bad in [
            "http://127.0.0.1/",
            "https://127.0.0.1:8000/",
            "http://localhost:8000/",
            "http://example.com:8000/",
            "http://user@127.0.0.1:8000/",
            "file:///C:/Windows/System32/calc.exe",
            "http://127.0.0.1.example.com:80/",
            "javascript:alert(1)",
        ] {
            assert!(local_service_url(bad).is_none(), "{bad}");
        }
    }
}
