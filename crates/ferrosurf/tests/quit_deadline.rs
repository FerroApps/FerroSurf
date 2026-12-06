//! Quitting must end the process even when Servo cannot shut down cleanly.
//!
//! A page blocked in a synchronous XHR to a server that never answers kept Servo's script thread
//! (and with it the whole process) alive forever after the window closed. The browser is run in
//! `--screenshot` mode, which quits on its own once the page is captured.
//!
//! Needs a display: `xvfb-run -a cargo test -p ferrosurf --test quit_deadline`. Skipped without
//! one (unless `FERROSURF_EXPECT_DISPLAY=1`).

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const PAGE: &str = "<!doctype html><title>stuck</title><p>sync xhr</p><script>\
    setTimeout(function () {\
      var x = new XMLHttpRequest();\
      x.open('GET', '/never', false);\
      x.send();\
    }, 200);\
    </script>";

fn has_display() -> bool {
    std::env::var_os("DISPLAY").is_some() || std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Serves `PAGE` for any path except `/never`, which is accepted and never answered.
fn serve(listener: TcpListener) {
    let mut stuck = Vec::new();
    for stream in listener.incoming().flatten() {
        let mut reader = BufReader::new(match stream.try_clone() {
            Ok(s) => s,
            Err(_) => continue,
        });
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).is_err() {
            continue;
        }
        if request_line.contains("/never") {
            stuck.push(stream);
            continue;
        }
        respond(stream, PAGE);
    }
}

fn respond(mut stream: TcpStream, body: &str) {
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
}

#[test]
fn quit_finishes_while_a_page_is_stuck_in_sync_xhr() {
    if !has_display() {
        assert!(
            std::env::var_os("FERROSURF_EXPECT_DISPLAY").is_none(),
            "FERROSURF_EXPECT_DISPLAY is set but there is no display"
        );
        eprintln!("skipped: no display (run under xvfb-run)");
        return;
    }
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::thread::spawn(move || serve(listener));

    let data = tempfile::tempdir().expect("tempdir");
    let shot = data.path().join("shot.png");
    let start = Instant::now();
    let mut child = Command::new(env!("CARGO_BIN_EXE_ferrosurf"))
        .arg("--data-dir")
        .arg(data.path())
        .arg("--no-restore")
        .arg("--window-size")
        .arg("800x600")
        .arg("--screenshot")
        .arg(&shot)
        .arg("--screenshot-delay")
        .arg("2")
        .arg(format!("http://127.0.0.1:{port}/stuck.html"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start ferrosurf");

    // Startup + load + 2 s delay + the 2 s engine deadline, with plenty of slack for slow CI.
    let limit = Duration::from_secs(60);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break status;
        }
        if start.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            panic!("ferrosurf did not exit within {limit:?} after quitting");
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(status.success(), "exit status {status}");
    assert!(
        shot.exists(),
        "the screenshot (and with it the quit) never happened"
    );
}
