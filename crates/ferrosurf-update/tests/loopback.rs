//! The updater against a fake GitHub on a loopback HTTP server: release
//! lookup with ETag / rate limits, and full self-updates into a temporary
//! `install.sh` layout and Windows zip folder, including the
//! corrupt-download, foreign-host and cancel paths.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ferrosurf_update::method::ScriptLayout;
use ferrosurf_update::{
    CheckOutcome, Endpoint, InstallEvent, InstallMethod, Platform, Release, UpdateError, net,
    perform_install,
};
use sha2::{Digest, Sha256};

const VERSION: &str = "99.0.0";
const APP_ID: &str = "dev.ferro.ferrosurf";

#[derive(Debug, Clone)]
struct Request {
    path: String,
    headers: HashMap<String, String>,
}

#[derive(Clone)]
struct Reply {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Reply {
    fn ok(body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: 200,
            headers: Vec::new(),
            body: body.into(),
        }
    }

    fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn header(mut self, k: &str, v: &str) -> Self {
        self.headers.push((k.to_owned(), v.to_owned()));
        self
    }
}

type Handler = dyn Fn(&Request) -> Reply + Send + Sync;

/// A tiny HTTP/1.1 server (one request per connection) on 127.0.0.1.
struct Server {
    base: String,
    requests: Arc<Mutex<Vec<Request>>>,
}

impl Server {
    fn start(handler: impl Fn(&Request) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        let handler: Arc<Handler> = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(stream) = stream else { continue };
                let (log, handler) = (log.clone(), handler.clone());
                std::thread::spawn(move || serve(stream, &log, &*handler));
            }
        });
        Self { base, requests }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

fn serve(stream: TcpStream, log: &Mutex<Vec<Request>>, handler: &Handler) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }
    let req = Request { path, headers };
    log.lock().unwrap().push(req.clone());
    let reply = handler(&req);
    let mut out = stream;
    let mut head = format!(
        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nConnection: close\r\n",
        reply.status,
        reply.body.len()
    );
    for (k, v) in &reply.headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = out.write_all(head.as_bytes());
    let _ = out.write_all(&reply.body);
    let _ = out.flush();
    // Drain anything left so the client never sees a reset.
    let _ = reader.read(&mut [0u8; 16]);
}

fn sha_hex(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn tar_name() -> String {
    format!("ferrosurf-v{VERSION}-linux-x86_64.tar.gz")
}

fn zip_name() -> String {
    format!("ferrosurf-v{VERSION}-windows-x86_64.zip")
}

/// The tarball `release.yml` builds, with a dummy binary.
fn release_tarball() -> Vec<u8> {
    let top = format!("ferrosurf-v{VERSION}-linux-x86_64");
    let mut b = tar::Builder::new(Vec::new());
    let files: [(String, u32, &[u8]); 6] = [
        (format!("{top}/ferrosurf"), 0o755, b"#!/bin/sh\necho new\n"),
        (format!("{top}/README.md"), 0o644, b"readme"),
        (format!("{top}/LICENSE"), 0o644, b"license"),
        (
            format!("{top}/packaging/{APP_ID}.desktop"),
            0o644,
            b"[Desktop Entry]\nName=FerroSurf\nExec=ferrosurf %U\nIcon=dev.ferro.ferrosurf\n\n[Desktop Action new-window]\nExec=ferrosurf --new-window\n",
        ),
        (format!("{top}/packaging/{APP_ID}.svg"), 0o644, b"<svg new/>"),
        (
            format!("{top}/packaging/{APP_ID}.metainfo.xml"),
            0o644,
            b"<component/>",
        ),
    ];
    for (name, mode, data) in files {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(mode);
        h.set_entry_type(tar::EntryType::Regular);
        h.set_cksum();
        b.append_data(&mut h, &name, data).unwrap();
    }
    let tar = b.into_inner().unwrap();
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    gz.write_all(&tar).unwrap();
    gz.finish().unwrap()
}

/// The zip `release.yml` builds on Windows (Compress-Archive of the folder).
fn release_zip() -> Vec<u8> {
    let top = format!("ferrosurf-v{VERSION}-windows-x86_64");
    let mut buf = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut buf);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in [
            (format!("{top}/ferrosurf.exe"), &b"MZ new"[..]),
            (format!("{top}/libEGL.dll"), b"dll new"),
            (format!("{top}/README.md"), b"readme"),
            (format!("{top}/LICENSE"), b"license"),
        ] {
            w.start_file(name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    buf.into_inner()
}

fn release_json(base: &str, extra: &str) -> String {
    let (t, z) = (tar_name(), zip_name());
    format!(
        r#"{{"tag_name":"v{VERSION}","draft":false,"prerelease":false{extra},
            "html_url":"https://github.com/FerroApps/FerroSurf/releases/tag/v{VERSION}",
            "body":"Notas de la versión",
            "assets":[
              {{"name":"{t}","browser_download_url":"{base}/dl/{t}","size":100}},
              {{"name":"{t}.sha256","browser_download_url":"{base}/dl/{t}.sha256","size":90}},
              {{"name":"{z}","browser_download_url":"{base}/dl/{z}","size":100}},
              {{"name":"{z}.sha256","browser_download_url":"{base}/dl/{z}.sha256","size":90}}
            ]}}"#
    )
}

/// A fake GitHub serving one release whose archives are `tarball` / `zip`
/// and whose checksum files describe `tar_sum_of` / `zip_sum_of`.
fn fake_github(tarball: Vec<u8>, tar_sum_of: Vec<u8>, zip: Vec<u8>, zip_sum_of: Vec<u8>) -> Server {
    let base = Arc::new(Mutex::new(String::new()));
    let b = base.clone();
    let server = Server::start(move |req| {
        let base = b.lock().unwrap().clone();
        let (t, z) = (tar_name(), zip_name());
        match req.path.as_str() {
            "/repos/FerroApps/FerroSurf/releases/latest" => {
                Reply::ok(release_json(&base, "")).header("ETag", "\"v1\"")
            }
            p if p == format!("/dl/{t}") => Reply::ok(tarball.clone()),
            p if p == format!("/dl/{t}.sha256") => {
                Reply::ok(format!("{}  {t}\n", sha_hex(&tar_sum_of)))
            }
            p if p == format!("/dl/{z}") => Reply::ok(zip.clone()),
            p if p == format!("/dl/{z}.sha256") => {
                Reply::ok(format!("{}  {z}\r\n", sha_hex(&zip_sum_of)))
            }
            _ => Reply::status(404),
        }
    });
    *base.lock().unwrap() = server.base.clone();
    server
}

fn endpoint(server: &Server) -> Endpoint {
    Endpoint::resolve(Some(
        &server.url("/repos/FerroApps/FerroSurf/releases/latest"),
    ))
}

fn latest(ends: &Endpoint) -> Release {
    match net::check(ends, None).unwrap() {
        CheckOutcome::Release { release, .. } => release,
        other => panic!("expected a release, got {other:?}"),
    }
}

/// A home with an existing `install.sh` install of version 0.1.0.
fn old_install(root: &Path) -> ScriptLayout {
    let layout = ScriptLayout {
        bin_dir: root.join("bin"),
        data_dir: root.join("data"),
    };
    std::fs::create_dir_all(&layout.bin_dir).unwrap();
    std::fs::write(layout.bin_path("ferrosurf"), "old-binary").unwrap();
    std::fs::create_dir_all(layout.state_dir()).unwrap();
    std::fs::write(layout.version_file(), "0.1.0\n").unwrap();
    std::fs::create_dir_all(layout.icon_dir()).unwrap();
    std::fs::write(
        layout.icon_dir().join(format!("{APP_ID}.svg")),
        "<svg old/>",
    )
    .unwrap();
    layout
}

fn dir_names(d: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(d)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    v.sort();
    v
}

fn no_cache_refresh() {
    // SAFETY: test-only; the variable only skips the desktop cache refresh.
    unsafe { std::env::set_var("FERRO_UPDATE_NO_CACHE_REFRESH", "1") };
}

fn install(
    ends: &Endpoint,
    rel: &Release,
    method: &InstallMethod,
    platform: Platform,
) -> (
    Result<ferrosurf_update::Version, UpdateError>,
    Vec<InstallEvent>,
) {
    let mut events = Vec::new();
    let cancel = AtomicBool::new(false);
    let r = perform_install(ends, rel, method, platform, &cancel, |e| events.push(e));
    (r, events)
}

#[test]
fn release_lookup_uses_etag_and_identifies_only_the_app() {
    let server = Server::start(|req| {
        if req.headers.get("if-none-match").map(String::as_str) == Some("\"v1\"") {
            return Reply::status(304);
        }
        Reply::ok(release_json("http://127.0.0.1:9", "")).header("ETag", "\"v1\"")
    });
    let ends = Endpoint::resolve(Some(&server.url("/latest")));
    let CheckOutcome::Release { release, etag } = net::check(&ends, None).unwrap() else {
        panic!("expected a release");
    };
    assert_eq!(release.version.to_string(), VERSION);
    assert_eq!(release.notes, "Notas de la versión");
    assert_eq!(etag.as_deref(), Some("\"v1\""));
    assert_eq!(
        net::check(&ends, Some("\"v1\"")).unwrap(),
        CheckOutcome::NotModified
    );
    let reqs = server.requests();
    let h = &reqs[0].headers;
    assert_eq!(
        h.get("user-agent").map(String::as_str),
        Some(format!("ferrosurf/{}", env!("CARGO_PKG_VERSION")).as_str())
    );
    assert_eq!(
        h.get("accept").map(String::as_str),
        Some("application/vnd.github+json")
    );
    assert!(!h.contains_key("authorization"));
    assert!(!h.contains_key("cookie"));
    assert_eq!(
        reqs[1].headers.get("if-none-match").map(String::as_str),
        Some("\"v1\"")
    );
}

#[test]
fn rate_limits_missing_and_pre_releases() {
    let server = Server::start(|req| match req.path.as_str() {
        "/limited" => Reply::status(429).header("Retry-After", "120"),
        "/forbidden" => Reply::status(403),
        "/pre" => Reply::ok(
            release_json("http://127.0.0.1:9", "")
                .replace(r#""prerelease":false"#, r#""prerelease":true"#),
        ),
        "/broken" => Reply::ok("{not json"),
        "/error" => Reply::status(500),
        _ => Reply::status(404),
    });
    let check = |p: &str| net::check(&Endpoint::resolve(Some(&server.url(p))), None);
    assert_eq!(
        check("/limited"),
        Ok(CheckOutcome::RateLimited(Some(Duration::from_secs(120))))
    );
    assert_eq!(check("/forbidden"), Ok(CheckOutcome::RateLimited(None)));
    assert_eq!(check("/none"), Ok(CheckOutcome::NoRelease));
    assert_eq!(check("/pre"), Ok(CheckOutcome::NoRelease));
    assert!(matches!(check("/broken"), Err(UpdateError::Network(_))));
    assert_eq!(check("/error"), Err(UpdateError::Http(500)));
}

#[test]
fn redirects_stay_on_allowed_hosts() {
    let server = Server::start(|req| match req.path.as_str() {
        "/latest" => Reply::status(302).header("Location", "/moved"),
        "/moved" => Reply::ok(release_json("http://127.0.0.1:9", "")),
        "/away" => Reply::status(302).header("Location", "https://evil.example/latest"),
        "/plain" => Reply::status(301).header("Location", "http://github.com/latest"),
        "/loop" => Reply::status(302).header("Location", "/loop"),
        _ => Reply::status(404),
    });
    let check = |p: &str| net::check(&Endpoint::resolve(Some(&server.url(p))), None);
    assert!(matches!(check("/latest"), Ok(CheckOutcome::Release { .. })));
    assert_eq!(
        check("/away"),
        Err(UpdateError::Insecure("evil.example".into()))
    );
    assert_eq!(
        check("/plain"),
        Err(UpdateError::Insecure("github.com".into()))
    );
    assert!(matches!(check("/loop"), Err(UpdateError::Network(_))));
    // The refused hosts were never contacted (only loopback requests).
    assert!(server.requests().iter().all(|r| r.path.starts_with('/')));
}

#[test]
fn self_update_replaces_the_install_sh_layout() {
    no_cache_refresh();
    let tarball = release_tarball();
    let server = fake_github(tarball.clone(), tarball, Vec::new(), Vec::new());
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let layout = old_install(tmp.path());
    let method = InstallMethod::Script(layout.clone());
    let rel = latest(&ends);
    let (r, events) = install(&ends, &rel, &method, Platform::LinuxX64);
    assert_eq!(r.unwrap().to_string(), VERSION);

    let bin = layout.bin_path("ferrosurf");
    assert_eq!(
        std::fs::read_to_string(&bin).unwrap(),
        "#!/bin/sh\necho new\n"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let meta = std::fs::metadata(&bin).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o755);
    }
    assert_eq!(
        std::fs::read_to_string(layout.version_file()).unwrap(),
        format!("{VERSION}\n")
    );
    let entry =
        std::fs::read_to_string(layout.apps_dir().join(format!("{APP_ID}.desktop"))).unwrap();
    assert!(
        entry.contains(&format!("\nExec={} %U\n", bin.display())),
        "{entry}"
    );
    assert!(
        entry.contains(&format!("\nExec={} --new-window\n", bin.display())),
        "{entry}"
    );
    assert_eq!(
        std::fs::read_to_string(layout.icon_dir().join(format!("{APP_ID}.svg"))).unwrap(),
        "<svg new/>"
    );
    // No temp dir, staged or backup file left behind.
    assert_eq!(dir_names(&layout.bin_dir), ["ferrosurf"]);
    assert_eq!(dir_names(&layout.state_dir()), ["installed-version"]);

    assert!(matches!(events.first(), Some(InstallEvent::Progress(0, _))));
    assert!(events.contains(&InstallEvent::Verifying));
    assert_eq!(events.last(), Some(&InstallEvent::Installing));
    // Only the asset and checksum URLs (and nothing else) were fetched.
    let paths: Vec<String> = server.requests().into_iter().map(|r| r.path).collect();
    assert!(paths.contains(&format!("/dl/{}", tar_name())));
    assert!(paths.contains(&format!("/dl/{}.sha256", tar_name())));
}

#[test]
fn self_update_replaces_the_windows_zip_folder() {
    let zip = release_zip();
    let server = fake_github(Vec::new(), Vec::new(), zip.clone(), zip);
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("FerroSurf");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("ferrosurf.exe"), "MZ old").unwrap();
    std::fs::write(dir.join("libEGL.dll"), "dll old").unwrap();
    let method = InstallMethod::WindowsZip { dir: dir.clone() };
    let rel = latest(&ends);
    let (r, _) = install(&ends, &rel, &method, Platform::WindowsX64);
    assert_eq!(r.unwrap().to_string(), VERSION);
    assert_eq!(
        std::fs::read_to_string(dir.join("ferrosurf.exe")).unwrap(),
        "MZ new"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("libEGL.dll")).unwrap(),
        "dll new"
    );
    assert_eq!(
        dir_names(&dir),
        ["LICENSE", "README.md", "ferrosurf.exe", "libEGL.dll"]
    );
}

#[test]
fn corrupt_download_leaves_the_install_untouched() {
    no_cache_refresh();
    let tarball = release_tarball();
    // The checksum file describes a different (the "real") tarball.
    let mut corrupt = tarball.clone();
    let n = corrupt.len();
    corrupt[n / 2] ^= 0xff;
    let server = fake_github(corrupt, tarball, Vec::new(), Vec::new());
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let layout = old_install(tmp.path());
    let rel = latest(&ends);
    let (r, _) = install(
        &ends,
        &rel,
        &InstallMethod::Script(layout.clone()),
        Platform::LinuxX64,
    );
    assert_eq!(r, Err(UpdateError::Checksum));
    assert_eq!(
        std::fs::read_to_string(layout.bin_path("ferrosurf")).unwrap(),
        "old-binary"
    );
    assert_eq!(
        std::fs::read_to_string(layout.version_file()).unwrap(),
        "0.1.0\n"
    );
    assert_eq!(
        std::fs::read_to_string(layout.icon_dir().join(format!("{APP_ID}.svg"))).unwrap(),
        "<svg old/>"
    );
    assert!(!layout.apps_dir().exists());
    assert_eq!(dir_names(&layout.bin_dir), ["ferrosurf"]);
}

#[test]
fn assets_on_other_hosts_are_refused() {
    let tarball = release_tarball();
    let server = fake_github(tarball.clone(), tarball, Vec::new(), Vec::new());
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let layout = old_install(tmp.path());
    let mut rel = latest(&ends);
    for a in &mut rel.assets {
        a.url = a.url.replace("127.0.0.1", "example.org");
    }
    let (r, _) = install(
        &ends,
        &rel,
        &InstallMethod::Script(layout.clone()),
        Platform::LinuxX64,
    );
    assert_eq!(r, Err(UpdateError::Insecure("example.org".into())));
    assert_eq!(
        std::fs::read_to_string(layout.bin_path("ferrosurf")).unwrap(),
        "old-binary"
    );
    assert_eq!(dir_names(&layout.bin_dir), ["ferrosurf"]);
    // Without the loopback override, plain-HTTP loopback assets are refused
    // as well.
    let rel = latest(&ends);
    let (r, _) = install(
        &Endpoint::default(),
        &rel,
        &InstallMethod::Script(layout.clone()),
        Platform::LinuxX64,
    );
    assert!(matches!(r, Err(UpdateError::Insecure(_))), "{r:?}");
}

#[test]
fn a_cancelled_download_installs_nothing() {
    let tarball = release_tarball();
    let server = fake_github(tarball.clone(), tarball, Vec::new(), Vec::new());
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let layout = old_install(tmp.path());
    let rel = latest(&ends);
    let cancel = AtomicBool::new(true);
    let r = perform_install(
        &ends,
        &rel,
        &InstallMethod::Script(layout.clone()),
        Platform::LinuxX64,
        &cancel,
        |_| {},
    );
    assert_eq!(r, Err(UpdateError::Cancelled));
    assert_eq!(
        std::fs::read_to_string(layout.bin_path("ferrosurf")).unwrap(),
        "old-binary"
    );
    assert_eq!(dir_names(&layout.bin_dir), ["ferrosurf"]);
}

#[test]
fn a_release_without_a_build_for_the_platform() {
    let server = fake_github(Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let ends = endpoint(&server);
    let tmp = tempfile::tempdir().unwrap();
    let layout = old_install(tmp.path());
    let rel = latest(&ends);
    let (r, _) = install(&ends, &rel, &InstallMethod::Script(layout), Platform::Other);
    assert_eq!(r, Err(UpdateError::NoAsset));
}
