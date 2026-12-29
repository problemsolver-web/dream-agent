//! `dream-http` — shared HTTP client for Dream Agent.
//!
//! One place for the two things ureq does not do on its own:
//!
//! 1. **Proxy**: honour `HTTPS_PROXY`/`https_proxy` for non-local
//!    hosts (curl does; ureq does not).
//! 2. **TLS roots**: trust the *system* certificate store
//!    (via `rustls-native-certs`) in addition to the Mozilla roots
//!    bundled with rustls. Sandboxed/proxied environments often
//!    terminate TLS with a local CA that curl trusts and rustls
//!    would otherwise reject as `UnknownIssuer`.
//!
//! The proxy URL may contain credentials — it is never logged.
//! Local hosts (localhost, 127.x, ::1) never go through the proxy.

use anyhow::Result;
use std::sync::Arc;

fn is_local_host(url: &str) -> bool {
    let authority = url
        .split("://")
        .nth(1)
        .unwrap_or(url)
        .split('/')
        .next()
        .unwrap_or("")
        .split('@')
        .next_back()
        .unwrap_or("");
    // Bracketed IPv6 (`[::1]:8080`) must not be split on ':'.
    let host = if let Some(rest) = authority.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        authority.split(':').next().unwrap_or(authority)
    };
    host == "localhost"
        || host == "::1"
        || host
            .parse::<std::net::Ipv4Addr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false)
}

/// Only http/https URLs may reach either transport. Without this, a
/// `file://` URL (or one starting with `-`, parsed as a curl option)
/// fell through to the curl fallback and read local files.
pub fn validate_http_url(url: &str) -> Result<()> {
    let rest = url
        .strip_prefix("http://")
        .or_else(|| url.strip_prefix("https://"))
        .ok_or_else(|| anyhow::anyhow!("only http:// and https:// URLs are allowed: {url}"))?;
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    if host.is_empty() || url.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(anyhow::anyhow!("malformed URL: {url}"));
    }
    Ok(())
}

const MAX_BODY_BYTES: u64 = 16 * 1024 * 1024;

fn read_body_capped(mut resp: ureq::http::Response<ureq::Body>, url: &str) -> Result<String> {
    // ureq 3 returns Ok for HTTP error statuses when
    // http_status_as_error is off (see agent_builder_for); restore
    // the ureq 2 contract here so callers fall back to curl on
    // 4xx/5xx instead of treating the error page as content.
    let status = resp.status().as_u16();
    if status >= 400 {
        return Err(anyhow::anyhow!("{} returned HTTP {}", url, status));
    }
    let buf = resp
        .body_mut()
        .with_config()
        .limit(MAX_BODY_BYTES + 1)
        .read_to_vec()
        .map_err(|e| anyhow::anyhow!("reading {} failed: {}", url, e))?;
    if buf.len() as u64 > MAX_BODY_BYTES {
        return Err(anyhow::anyhow!(
            "response from {} exceeds the {} MiB limit",
            url,
            MAX_BODY_BYTES / 1024 / 1024
        ));
    }
    String::from_utf8(buf)
        .map_err(|e| anyhow::anyhow!("response from {} was not UTF-8: {}", url, e))
}

fn tls_config() -> ureq::tls::TlsConfig {
    // System roots first (covers intercepting proxies' local CA).
    // rustls-native-certs 0.8 returns a CertificateResult struct,
    // not a Result: certs plus a list of per-cert load errors.
    let native = rustls_native_certs::load_native_certs();
    if !native.errors.is_empty() {
        log_verbose(&format!(
            "{} native TLS root(s) failed to load; continuing with the rest",
            native.errors.len()
        ));
    }
    let mut certs: Vec<ureq::tls::Certificate<'static>> = native
        .certs
        .iter()
        .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned())
        .collect();
    // Mozilla roots as a fallback, so a machine with an empty or
    // missing system store still works.
    // webpki-root-certs (DER) rather than webpki-roots (trust
    // anchors): ureq 3 root config takes certificates, and a
    // trust anchor cannot be converted back to a certificate.
    certs.extend(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .map(|c| ureq::tls::Certificate::from_der(c.as_ref()).to_owned()),
    );
    // Pin ring explicitly: ureq's default rustls feature enables
    // aws-lc-rs, so this workspace uses rustls-no-provider and
    // supplies ring here (no aws-lc build dependency). The
    // provider is still fully supported for TLS 1.2/1.3.
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    ureq::tls::TlsConfig::builder()
        .root_certs(ureq::tls::RootCerts::new_with_certs(&certs))
        .unversioned_rustls_crypto_provider(Arc::new(provider))
        .build()
}

/// Diagnostics are quiet by default: the curl fallback fires on
/// every fetch behind a TLS-terminating proxy, and the noise drowns
/// the run report. Set `DREAM_HTTP_VERBOSE=1` to see them.
fn verbose() -> bool {
    std::env::var("DREAM_HTTP_VERBOSE")
        .map(|v| v == "1")
        .unwrap_or(false)
}

fn log_verbose(msg: &str) {
    if verbose() {
        eprintln!("dream-http: {}", msg);
    }
}

/// A ureq agent with system TLS roots and proxy support.
/// `timeout_secs` bounds the whole request.
pub fn agent(timeout_secs: u64) -> ureq::Agent {
    agent_builder(timeout_secs, 5).build().new_agent()
}

/// A ureq agent for a specific URL: same as [`agent`], plus the
/// environment proxy for non-local hosts.
pub fn agent_for(url: &str, timeout_secs: u64) -> ureq::Agent {
    agent_builder_for(url, timeout_secs, 5).build().new_agent()
}

/// A ureq agent for a specific URL that never follows redirects.
/// Callers that must re-validate every hop — e.g. `web_fetch` with
/// its domain allowlist — follow redirects manually, so an
/// allowlisted domain cannot 302 to a private host (M6).
pub fn agent_for_no_redirects(url: &str, timeout_secs: u64) -> ureq::Agent {
    agent_builder_for(url, timeout_secs, 0).build().new_agent()
}

fn agent_builder(
    timeout_secs: u64,
    max_redirects: u32,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(timeout_secs)))
        .tls_config(tls_config())
        .max_redirects(max_redirects)
        // Callers check status themselves (manual redirect
        // validation, provider error bodies); ureq 3 would
        // otherwise discard the response on 4xx/5xx.
        .http_status_as_error(false)
}

fn agent_builder_for(
    url: &str,
    timeout_secs: u64,
    max_redirects: u32,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    let mut builder = agent_builder(timeout_secs, max_redirects);
    if !is_local_host(url) {
        if let Ok(proxy_url) =
            std::env::var("HTTPS_PROXY").or_else(|_| std::env::var("https_proxy"))
        {
            if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
                builder = builder.proxy(Some(proxy));
            }
        }
    }
    builder
}

/// GET a URL to a string. Used by the research engine and other
/// callers that need plain fetching.
///
/// Transport: the native rustls client first (system roots + env
/// proxy). If that fails, fall back to the system `curl` binary,
/// which uses the OS TLS stack. This matters in sandboxed or
/// corporate environments whose TLS-terminating proxy accepts
/// OpenSSL (curl) but closes rustls sessions before any response
/// bytes — observed in the Dream Agent dev VM in Nov 2026. If
/// neither transport works, the error is reported honestly and no
/// content is invented.
pub fn get_string(url: &str, user_agent: &str) -> Result<String> {
    validate_http_url(url)?;
    match native_get(url, user_agent) {
        Ok(body) => Ok(body),
        Err(native_err) => {
            log_verbose(&format!(
                "native fetch failed ({}); retrying with system curl",
                native_err
            ));
            curl_get(url, user_agent, 15)
        }
    }
}

/// POST a JSON body and return the response body as a string.
/// Native rustls client first (system roots + env proxy); on
/// failure, system curl with the JSON on stdin. Headers are
/// passed as (name, value) pairs; the Authorization value is
/// never logged.
pub fn post_json(url: &str, body: &serde_json::Value, headers: &[(&str, &str)]) -> Result<String> {
    validate_http_url(url)?;
    let text = body.to_string();
    match native_post_json(url, &text, headers) {
        Ok(body) => Ok(body),
        Err(native_err) => {
            log_verbose(&format!(
                "native POST failed ({}); retrying with system curl",
                native_err
            ));
            curl_post_json(url, &text, headers)
        }
    }
}

fn native_post_json(url: &str, body: &str, headers: &[(&str, &str)]) -> Result<String> {
    let mut req = agent_for(url, 60)
        .post(url)
        .header("Content-Type", "application/json");
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let resp = req
        .send(body)
        .map_err(|e| anyhow::anyhow!("POST {} failed: {}", url, e))?;
    read_body_capped(resp, url)
}

fn curl_post_json(url: &str, body: &str, headers: &[(&str, &str)]) -> Result<String> {
    use std::io::Write;
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-sS",
        "--fail",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--max-filesize",
        "16777216",
        "-X",
        "POST",
        "-H",
        "Content-Type: application/json",
    ]);
    for (name, value) in headers {
        cmd.args(["-H", &format!("{}: {}", name, value)]);
    }
    cmd.args(["--max-time", "60", "--data-binary", "@-", "--", url]);
    cmd.stdin(std::process::Stdio::piped());
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| {
        anyhow::anyhow!(
            "curl fallback unavailable ({}); native POST already failed",
            e
        )
    })?;
    if let Some(stdin) = child.stdin.as_mut() {
        let _ = stdin.write_all(body.as_bytes());
    }
    let out = child
        .wait_with_output()
        .map_err(|e| anyhow::anyhow!("curl POST {} failed: {}", url, e))?;
    if !out.status.success() {
        return Err(anyhow::anyhow!(
            "curl POST {} failed ({}): {}",
            url,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    String::from_utf8(out.stdout)
        .map_err(|e| anyhow::anyhow!("curl response for {} was not UTF-8: {}", url, e))
}

/// GET a URL to a string, with extra headers (e.g. Bearer auth).
/// Same native-first, curl-fallback transport as [`get_string`].
pub fn get_string_with_headers(
    url: &str,
    user_agent: &str,
    headers: &[(&str, &str)],
) -> Result<String> {
    validate_http_url(url)?;
    match native_get_with_headers(url, user_agent, headers) {
        Ok(body) => Ok(body),
        Err(native_err) => {
            log_verbose(&format!(
                "native fetch failed ({}); retrying with system curl",
                native_err
            ));
            curl_get_with_headers(url, user_agent, headers, 15)
        }
    }
}

fn native_get_with_headers(
    url: &str,
    user_agent: &str,
    headers: &[(&str, &str)],
) -> Result<String> {
    let mut req = agent_for(url, 15).get(url).header("User-Agent", user_agent);
    for (name, value) in headers {
        req = req.header(*name, *value);
    }
    let resp = req
        .call()
        .map_err(|e| anyhow::anyhow!("GET {} failed: {}", url, e))?;
    read_body_capped(resp, url)
}

fn curl_get_with_headers(
    url: &str,
    user_agent: &str,
    headers: &[(&str, &str)],
    timeout_secs: u64,
) -> Result<String> {
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "-sS",
        "--fail",
        "-L",
        "--proto",
        "=http,https",
        "--proto-redir",
        "=http,https",
        "--max-filesize",
        "16777216",
        "--max-time",
        &timeout_secs.to_string(),
        "-A",
        user_agent,
    ]);
    for (name, value) in headers {
        cmd.args(["-H", &format!("{}: {}", name, value)]);
    }
    cmd.args(["--", url]);
    let output = cmd.output().map_err(|e| {
        anyhow::anyhow!(
            "curl fallback unavailable ({}); native fetch already failed",
            e
        )
    })?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "curl GET {} failed ({}): {}",
            url,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| anyhow::anyhow!("curl response for {} was not UTF-8: {}", url, e))
}

fn native_get(url: &str, user_agent: &str) -> Result<String> {
    let resp = agent_for(url, 15)
        .get(url)
        .header("User-Agent", user_agent)
        .call()
        .map_err(|e| anyhow::anyhow!("GET {} failed: {}", url, e))?;
    read_body_capped(resp, url)
}

/// Fetch via the system curl binary. curl reads `HTTPS_PROXY` and
/// the system CA store on its own. Returns an error (never invented
/// content) when curl is missing, times out, or the server errors.
fn curl_get(url: &str, user_agent: &str, timeout_secs: u64) -> Result<String> {
    let output = std::process::Command::new("curl")
        .args([
            "-sS",
            "--fail",
            "-L",
            "--proto",
            "=http,https",
            "--proto-redir",
            "=http,https",
            "--max-filesize",
            "16777216",
            "--max-time",
            &timeout_secs.to_string(),
            "-A",
            user_agent,
            "--",
            url,
        ])
        .output()
        .map_err(|e| {
            anyhow::anyhow!(
                "curl fallback unavailable ({}); native fetch already failed",
                e
            )
        })?;
    if !output.status.success() {
        return Err(anyhow::anyhow!(
            "curl GET {} failed ({}): {}",
            url,
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    String::from_utf8(output.stdout)
        .map_err(|e| anyhow::anyhow!("curl response for {} was not UTF-8: {}", url, e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_hosts_never_use_the_proxy() {
        assert!(is_local_host("http://localhost:11434/v1/chat/completions"));
        assert!(is_local_host("http://127.0.0.1:8080/health"));
        assert!(!is_local_host("https://en.wikipedia.org/wiki/Rust"));
        assert!(!is_local_host("https://api.github.com/repos/a/b"));
    }

    #[test]
    fn agent_builds_with_system_roots() {
        // Just proves the TLS config construction does not panic.
        let _agent = agent(5);
        let _agent = agent_for("https://example.com", 5);
    }

    /// One-shot HTTP server returning a fixed status/body.
    fn serve_once(status: u16, body: &'static str) -> String {
        use std::io::{Read as _, Write as _};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf);
                let resp = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes());
            }
        });
        format!("http://{addr}/")
    }

    #[test]
    fn http_error_status_is_an_error_not_content() {
        // ureq 3 returns Ok for 4xx/5xx with http_status_as_error
        // off; read_body_capped must restore the error contract so
        // get_string falls back to curl instead of returning the
        // error page as if it were content.
        let url = serve_once(404, "not here");
        let err = native_get(&url, "test").unwrap_err().to_string();
        assert!(err.contains("404"), "{err}");
        let url = serve_once(200, "hello");
        assert_eq!(native_get(&url, "test").unwrap(), "hello");
    }

    #[test]
    fn post_json_to_a_dead_local_port_fails_honestly() {
        // 127.0.0.1:1 refuses connections; both transports must
        // fail with an error, never with invented content.
        let r = post_json(
            "http://127.0.0.1:1/v1/test",
            &serde_json::json!({"hello": "world"}),
            &[],
        );
        assert!(r.is_err());
    }
}
