//! The one HTTP request of a check, and release downloads (blocking, `ureq`).
//!
//! HTTPS only (plain `http://` for loopback test servers named by
//! `FERRO_RELEASE_API`), redirects followed by hand and only to GitHub's
//! hosts, size caps and timeouts. No cookies, no account data, no machine
//! id: just a `User-Agent: ferrosurf/<version>`.

use ferrosurf_core::i18n::tr;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::UpdateError;
use crate::release::{MAX_RELEASE_JSON, MAX_SHA_FILE, Release, ReleaseError};

/// Largest archive downloaded.
pub const MAX_DOWNLOAD: u64 = 400 * 1024 * 1024;
/// Most redirects followed per request.
pub const MAX_REDIRECTS: usize = 5;
/// Hosts a request may start on or be redirected to: the API and GitHub's
/// download hosts.
pub const ALLOWED_HOSTS: [&str; 4] = [
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// `ferrosurf/<version>`: the only identifying header sent.
pub fn user_agent() -> String {
    format!("{}/{}", crate::CRATE, env!("CARGO_PKG_VERSION"))
}

/// `scheme://host[:port]/path`: GitHub asset URLs carry signed query
/// strings, which never go into logs.
pub fn redact_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(u) => {
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!(
                "{}://{}{port}{}",
                u.scheme(),
                u.host_str().unwrap_or(""),
                u.path()
            )
        }
        Err(_) => "<invalid url>".to_owned(),
    }
}

fn is_loopback(u: &url::Url) -> bool {
    match u.host() {
        Some(url::Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    }
}

/// Whether the updater may fetch `url`: HTTPS to one of `hosts`, or
/// plain HTTP to loopback when `allow_loopback` (tests).
pub fn url_allowed(url: &url::Url, hosts: &[&str], allow_loopback: bool) -> bool {
    match url.scheme() {
        "https" => {
            url.host_str()
                .is_some_and(|h| hosts.iter().any(|a| h.eq_ignore_ascii_case(a)))
                || (allow_loopback && is_loopback(url))
        }
        "http" => allow_loopback && is_loopback(url),
        _ => false,
    }
}

/// Where release information comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    /// The full `releases/latest` URL.
    pub api_url: String,
    /// A loopback override (`FERRO_RELEASE_API`): loopback URLs (API,
    /// assets, redirects) are then allowed too.
    pub loopback: bool,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            api_url: crate::API_URL.to_owned(),
            loopback: false,
        }
    }
}

impl Endpoint {
    /// GitHub, or `FERRO_RELEASE_API` (the same variable and meaning as in
    /// `install.sh`: the full "latest release" URL) when it is an HTTPS
    /// URL or a loopback HTTP URL.
    pub fn from_env() -> Self {
        Self::resolve(std::env::var("FERRO_RELEASE_API").ok().as_deref())
    }

    pub fn resolve(over: Option<&str>) -> Self {
        let Some(raw) = over.map(str::trim).filter(|s| !s.is_empty()) else {
            return Self::default();
        };
        match url::Url::parse(raw) {
            Ok(u) if u.scheme() == "https" && u.host_str().is_some() => Self {
                api_url: raw.to_owned(),
                loopback: is_loopback(&u),
            },
            Ok(u) if u.scheme() == "http" && is_loopback(&u) => Self {
                api_url: raw.to_owned(),
                loopback: true,
            },
            _ => {
                log::warn!("FERRO_RELEASE_API ignored (needs https or a loopback http URL)");
                Self::default()
            }
        }
    }

    /// The hosts a request may go to: GitHub's, plus the override's own
    /// host (a mirror named by `FERRO_RELEASE_API`) for the check itself.
    fn check_allowed(&self, u: &url::Url) -> bool {
        url_allowed(u, &ALLOWED_HOSTS, self.loopback)
            || url::Url::parse(&self.api_url).is_ok_and(|api| {
                api.scheme() == u.scheme()
                    && api.host_str() == u.host_str()
                    && api.port_or_known_default() == u.port_or_known_default()
            })
    }
}

/// The HTTP agent of the updater (built per request: nothing is kept in
/// memory between checks). Redirects are not followed by `ureq`: [`get`]
/// follows them by hand, checking every hop.
fn agent(endpoint: &Endpoint, total: Duration, compressed: bool) -> ureq::Agent {
    let mut b = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .max_redirects(0)
        .https_only(!endpoint.loopback)
        .user_agent(user_agent())
        .timeout_global(Some(total))
        .timeout_connect(Some(Duration::from_secs(15)))
        .timeout_per_read(Some(Duration::from_secs(30)));
    if !compressed {
        // Archives are counted and hashed byte for byte.
        b = b.accept_encoding("");
    }
    if endpoint.loopback {
        // A loopback test server is never reached through a proxy.
        b = b.proxy(None);
    }
    b.build().into()
}

/// Maps a `ureq` error to a user-facing message without the URL (signed
/// query strings must not reach logs or the UI).
fn net_err(e: ureq::Error) -> UpdateError {
    let msg = match e {
        ureq::Error::Timeout(_) => tr("tiempo de espera agotado").to_owned(),
        ureq::Error::HostNotFound => tr("no se encontró el servidor").to_owned(),
        ureq::Error::ConnectionFailed => tr("no se pudo conectar").to_owned(),
        ureq::Error::Io(e) => e.to_string(),
        ureq::Error::Tls(m) => format!("TLS: {m}"),
        ureq::Error::Rustls(e) => format!("TLS: {e}"),
        ureq::Error::BadUri(_) | ureq::Error::RequireHttpsOnly(_) => {
            return UpdateError::Insecure(tr("URL no válida").into());
        }
        _ => tr("error de conexión").to_owned(),
    };
    UpdateError::Network(msg)
}

fn io_net_err(e: std::io::Error) -> UpdateError {
    // `ureq` reports body errors as `io::Error`s wrapping its own error.
    match e.into_inner() {
        Some(inner) => match inner.downcast::<ureq::Error>() {
            Ok(u) => net_err(*u),
            Err(other) => UpdateError::Network(other.to_string()),
        },
        None => UpdateError::Network(tr("la conexión se interrumpió").into()),
    }
}

/// A GET that follows up to [`MAX_REDIRECTS`] redirects, each target
/// checked with `allowed` before it is requested.
fn get(
    agent: &ureq::Agent,
    start: url::Url,
    headers: &[(&str, &str)],
    allowed: impl Fn(&url::Url) -> bool,
) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
    let mut url = start;
    for _ in 0..=MAX_REDIRECTS {
        if !allowed(&url) {
            log::warn!("update: refused {}", redact_url(url.as_str()));
            return Err(UpdateError::Insecure(
                url.host_str().unwrap_or("?").to_owned(),
            ));
        }
        let mut req = agent.get(url.as_str());
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let resp = req.call().map_err(net_err)?;
        let status = resp.status().as_u16();
        if !matches!(status, 301 | 302 | 303 | 307 | 308) {
            return Ok(resp);
        }
        let next = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .and_then(|loc| url.join(loc).ok())
            .ok_or_else(|| UpdateError::Insecure(format!("redirect ({status})")))?;
        log::debug!(
            "update: redirect {} -> {}",
            redact_url(url.as_str()),
            redact_url(next.as_str())
        );
        url = next;
    }
    Err(UpdateError::Network("demasiadas redirecciones".into()))
}

/// What a check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// `304 Not Modified`: the cached release still stands.
    NotModified,
    Release {
        release: Release,
        etag: Option<String>,
    },
    /// The latest release is a draft / pre-release / odd tag, or none is
    /// published: nothing to offer.
    NoRelease,
    /// 403 / 429: back off for this long.
    RateLimited(Option<Duration>),
}

/// `GET releases/latest` with `If-None-Match` (blocking).
pub fn check(endpoint: &Endpoint, etag: Option<&str>) -> Result<CheckOutcome, UpdateError> {
    let start = url::Url::parse(&endpoint.api_url)
        .map_err(|_| UpdateError::Insecure(tr("URL no válida").into()))?;
    let a = agent(endpoint, Duration::from_secs(30), true);
    let mut headers = vec![
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2022-11-28"),
    ];
    if let Some(tag) = etag {
        headers.push(("If-None-Match", tag));
    }
    let resp = get(&a, start, &headers, |u| endpoint.check_allowed(u))?;
    let status = resp.status().as_u16();
    match status {
        304 => return Ok(CheckOutcome::NotModified),
        403 | 429 => {
            return Ok(CheckOutcome::RateLimited(retry_after(|k| {
                resp.headers().get(k).and_then(|v| v.to_str().ok())
            })));
        }
        // No release published yet.
        404 => return Ok(CheckOutcome::NoRelease),
        200 => {}
        s => return Err(UpdateError::Http(s)),
    }
    let etag = resp
        .headers()
        .get("etag")
        .and_then(|v| v.to_str().ok())
        .filter(|v| v.len() < 200)
        .map(str::to_owned);
    let body = read_capped(resp.into_body(), MAX_RELEASE_JSON as u64)?;
    match Release::parse(&body) {
        Ok(release) => Ok(CheckOutcome::Release { release, etag }),
        Err(ReleaseError::Malformed) => Err(UpdateError::Network(
            tr("información de la versión mal formada").into(),
        )),
        Err(_) => Ok(CheckOutcome::NoRelease),
    }
}

/// `retry-after` (seconds) or `x-ratelimit-reset` (epoch seconds).
pub fn retry_after<'a>(header: impl Fn(&str) -> Option<&'a str>) -> Option<Duration> {
    let num = |k: &str| header(k).and_then(|v| v.trim().parse::<u64>().ok());
    if let Some(s) = num("retry-after") {
        return Some(Duration::from_secs(s));
    }
    let reset = num("x-ratelimit-reset")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(Duration::from_secs(reset.saturating_sub(now)))
}

fn read_capped(body: ureq::Body, cap: u64) -> Result<Vec<u8>, UpdateError> {
    if body.content_length().is_some_and(|n| n > cap) {
        return Err(UpdateError::TooLarge);
    }
    let mut out = Vec::new();
    body.into_reader()
        .take(cap + 1)
        .read_to_end(&mut out)
        .map_err(io_net_err)?;
    if out.len() as u64 > cap {
        return Err(UpdateError::TooLarge);
    }
    Ok(out)
}

fn checked_asset_url(url: &str, endpoint: &Endpoint) -> Result<url::Url, UpdateError> {
    let u = url::Url::parse(url).map_err(|_| UpdateError::Insecure(tr("URL no válida").into()))?;
    if url_allowed(&u, &ALLOWED_HOSTS, endpoint.loopback) {
        Ok(u)
    } else {
        Err(UpdateError::Insecure(
            u.host_str().unwrap_or("?").to_owned(),
        ))
    }
}

fn get_asset(
    endpoint: &Endpoint,
    url: &str,
    total: Duration,
) -> Result<ureq::http::Response<ureq::Body>, UpdateError> {
    let u = checked_asset_url(url, endpoint)?;
    let a = agent(endpoint, total, false);
    let resp = get(&a, u, &[("Accept", "application/octet-stream")], |u| {
        url_allowed(u, &ALLOWED_HOSTS, endpoint.loopback)
    })?;
    match resp.status().as_u16() {
        200 => Ok(resp),
        s => Err(UpdateError::Http(s)),
    }
}

/// Downloads the small `.sha256` file.
pub fn fetch_text(endpoint: &Endpoint, url: &str) -> Result<String, UpdateError> {
    log::info!("update: downloading checksum {}", redact_url(url));
    let resp = get_asset(endpoint, url, Duration::from_secs(60))?;
    let body = read_capped(resp.into_body(), MAX_SHA_FILE)?;
    String::from_utf8(body).map_err(|_| UpdateError::Checksum)
}

/// Streams `url` into `dest` (a new file), calling `progress(received,
/// total)` as bytes arrive, and returns the SHA-256 of what was written.
/// Setting `cancel` stops the download with [`UpdateError::Cancelled`].
pub fn download(
    endpoint: &Endpoint,
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<[u8; 32], UpdateError> {
    log::info!("update: downloading {}", redact_url(url));
    let resp = get_asset(endpoint, url, Duration::from_secs(30 * 60))?;
    let body = resp.into_body();
    let total = body.content_length();
    if total.is_some_and(|n| n > MAX_DOWNLOAD) {
        return Err(UpdateError::TooLarge);
    }
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest)
        .map_err(UpdateError::io)?;
    let mut reader = body.into_reader();
    let mut hasher = Sha256::new();
    let mut received = 0u64;
    let mut buf = vec![0u8; 64 * 1024];
    progress(0, total);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(UpdateError::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(io_net_err(e)),
        };
        received += n as u64;
        if received > MAX_DOWNLOAD {
            return Err(UpdateError::TooLarge);
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n]).map_err(UpdateError::io)?;
        progress(received, total);
    }
    if total.is_some_and(|n| n != received) {
        return Err(UpdateError::Network(
            tr("la descarga terminó antes de tiempo").into(),
        ));
    }
    file.flush().map_err(UpdateError::io)?;
    file.sync_all().map_err(UpdateError::io)?;
    Ok(hasher.finalize().into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redaction_strips_signed_queries() {
        assert_eq!(
            redact_url(
                "https://release-assets.githubusercontent.com/x/y.tar.gz?sig=SECRET&X-Amz=1"
            ),
            "https://release-assets.githubusercontent.com/x/y.tar.gz"
        );
        assert_eq!(
            redact_url("http://127.0.0.1:8080/a?token=x"),
            "http://127.0.0.1:8080/a"
        );
        assert_eq!(redact_url("::"), "<invalid url>");
    }

    #[test]
    fn only_github_hosts_over_https() {
        let ok = |s: &str, lb: bool| url_allowed(&url::Url::parse(s).unwrap(), &ALLOWED_HOSTS, lb);
        assert!(ok(
            "https://github.com/FerroApps/FerroSurf/releases/download/v1/x",
            false
        ));
        assert!(ok("https://api.github.com/repos/x", false));
        assert!(ok("https://objects.githubusercontent.com/a", false));
        assert!(ok("https://release-assets.githubusercontent.com/a", false));
        assert!(ok("https://GitHub.com/a", false));
        assert!(!ok("http://github.com/a", false));
        assert!(!ok("https://evil.example/a", false));
        assert!(!ok("https://github.com.evil.example/a", false));
        assert!(!ok("https://user@evil.example/github.com", false));
        assert!(!ok("http://127.0.0.1:9/a", false));
        assert!(ok("http://127.0.0.1:9/a", true));
        assert!(ok("http://localhost:9/a", true));
        assert!(ok("http://[::1]:9/a", true));
        assert!(!ok("http://10.0.0.1/a", true));
        assert!(!ok("file:///etc/passwd", true));
    }

    #[test]
    fn endpoint_override_follows_install_sh() {
        assert_eq!(Endpoint::resolve(None).api_url, crate::API_URL);
        assert!(crate::API_URL.contains("/repos/FerroApps/FerroSurf/releases/latest"));
        let e = Endpoint::resolve(Some("http://127.0.0.1:5000/latest.json"));
        assert!(e.loopback);
        assert_eq!(e.api_url, "http://127.0.0.1:5000/latest.json");
        let e = Endpoint::resolve(Some("https://mirror.example/latest"));
        assert!(!e.loopback);
        // The mirror itself may answer the check, but assets stay on GitHub.
        assert!(e.check_allowed(&url::Url::parse("https://mirror.example/other").unwrap()));
        assert!(!e.check_allowed(&url::Url::parse("https://other.example/x").unwrap()));
        assert!(checked_asset_url("https://mirror.example/a.tar.gz", &e).is_err());
        // Insecure or local-file overrides are ignored (unlike install.sh,
        // which also takes file:// for its tests).
        for bad in [
            "http://example.com/x",
            "file:///tmp/latest.json",
            "nonsense",
        ] {
            assert_eq!(Endpoint::resolve(Some(bad)).api_url, crate::API_URL);
        }
        assert_eq!(Endpoint::resolve(Some("  ")), Endpoint::default());
    }

    #[test]
    fn retry_after_headers() {
        assert_eq!(retry_after(|_| None), None);
        assert_eq!(
            retry_after(|k| (k == "retry-after").then_some("120")),
            Some(Duration::from_secs(120))
        );
        assert_eq!(
            retry_after(|k| (k == "x-ratelimit-reset").then_some("1")),
            Some(Duration::ZERO)
        );
    }

    #[test]
    fn user_agent_names_the_app_only() {
        assert_eq!(
            user_agent(),
            format!("ferrosurf/{}", env!("CARGO_PKG_VERSION"))
        );
    }
}
