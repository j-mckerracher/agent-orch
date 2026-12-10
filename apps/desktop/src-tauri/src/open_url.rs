//! Opens an external `http` or `https` URL in the user's default browser.
//!
//! Tauri's webview does not open `target="_blank"` links externally on its own,
//! so the UI calls this command instead. Only `http` and `https` URLs with a
//! host are accepted; every other scheme is refused before spawning a process.

use std::process::{Command, Stdio};

pub fn parse_http_url(raw: &str) -> Result<tauri::Url, String> {
    let parsed = tauri::Url::parse(raw.trim())
        .map_err(|_| "Only http and https links can be opened.".to_owned())?;
    if !matches!(parsed.scheme(), "http" | "https") || !parsed.has_host() {
        return Err("Only http and https links can be opened.".to_owned());
    }
    Ok(parsed)
}

#[tauri::command]
pub fn open_external_url(url: String) -> Result<(), String> {
    let parsed = parse_http_url(&url)?;
    launch_browser(parsed.as_str())
}

#[cfg(target_os = "macos")]
fn launch_browser(url: &str) -> Result<(), String> {
    Command::new("/usr/bin/open")
        .arg("--")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "Could not open the default browser.".to_owned())
}

#[cfg(target_os = "windows")]
fn launch_browser(url: &str) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .creation_flags(CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "Could not open the default browser.".to_owned())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn launch_browser(url: &str) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(url)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|_| "Could not open the default browser.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::parse_http_url;

    #[test]
    fn accepts_http_and_https_urls_with_host() {
        let https = parse_http_url("https://github.com/login/device").expect("https URL");
        assert_eq!(https.as_str(), "https://github.com/login/device");

        let http = parse_http_url("  http://localhost:8080/callback  ").expect("http URL");
        assert_eq!(http.as_str(), "http://localhost:8080/callback");
    }

    #[test]
    fn rejects_non_http_schemes_and_invalid_urls() {
        for bad in [
            "",
            "file:///etc/passwd",
            "javascript:alert(1)",
            "data:text/html,hi",
            "ftp://example.com/file",
            "https://",
            "not a url",
        ] {
            assert!(parse_http_url(bad).is_err(), "expected rejection for {bad:?}");
        }
    }
}
