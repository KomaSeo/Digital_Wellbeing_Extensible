//! Responsibility: Show the phone app's page in a PC browser, backed by the real phone library
//! and a sync server on this PC, to check the phone's screens without a phone.
//!
//! `POST /screen` (a report as the screen reader sends it) and `POST /poll` stand in for the
//! phone's screen reader, to try the app check.
//!
//! `cargo run -p digital_wellbeing_phone --example preview -- [port]` serves the page on
//! `http://127.0.0.1:<port>/` (8790 by default) with a stand-in for the Android bridge, and
//! starts a sync server on the next port (log in to `127.0.0.1:<port + 1>`). The phone's files
//! go to a fresh folder in the temp directory.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;

/// Stands in for `MainActivity.Bridge`: calls go to `/call`, stored values to localStorage.
const BRIDGE: &str = r#"<script>
const startQuery = new URLSearchParams(location.search);
window.DigitalWellbeing = {
  call(callId, method, params) {
    fetch("/call", { method: "POST", body: JSON.stringify({ method, params }) })
      .then((response) => response.text())
      .then((text) => window.nativeReply(callId, text));
  },
  get(key) { return localStorage.getItem("dw_" + key) || ""; },
  set(key, value) { if (value) localStorage.setItem("dw_" + key, value); else localStorage.removeItem("dw_" + key); },
  version() { return "preview"; },
  openDownload() { window.open("about:blank"); },
  screenReaderOn() { return localStorage.getItem("dw_screen_reader") === "on"; },
  openScreenReaderSettings() { localStorage.setItem("dw_screen_reader", "on"); },
  // The protection as the preview pretends it: ?owner=1&lock=1 in the address.
  protection() {
    return JSON.stringify({ owner: startQuery.get("owner") === "1", lockToApp: startQuery.get("lock") === "1", updating: false,
      setup: "adb shell dpm set-device-owner io.github.komaseo.digitalwellbeing/.OwnerReceiver" });
  },
  releaseOwner() { return true; },
  updateNow() {},
  takeScreen() { const screen = startQuery.get("screen") || ""; startQuery.delete("screen"); return screen; },
};
</script>
"#;

fn page() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../android/app/src/main/assets/phone.html");
    let html = std::fs::read_to_string(path).unwrap_or_else(|error| format!("page: {error}"));
    html.replacen("<script>", &format!("{BRIDGE}<script>"), 1)
}

fn answer(mut stream: TcpStream) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request_line = String::new();
    reader.read_line(&mut request_line)?;
    let mut length = 0usize;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0u8; length];
    reader.read_exact(&mut body)?;
    let (content_type, reply) = if request_line.starts_with("POST /screen ") {
        // Stands in for the screen reader: what is in front (`Native.screen`).
        (
            "application/json",
            digital_wellbeing_phone::screen::report(&String::from_utf8_lossy(&body)),
        )
    } else if let Some(size) = request_line
        .strip_prefix("POST /screenshot?")
        .and_then(|rest| rest.split_whitespace().next())
    {
        // A screenshot as the screen reader sends it: raw RGBA, `?<width>x<height>`.
        let (width, height) = size.split_once('x').unwrap_or(("0", "0"));
        digital_wellbeing_phone::screen::deliver_screenshot(
            body,
            width.parse().unwrap_or(0),
            height.parse().unwrap_or(0),
        );
        ("application/json", "{}".to_string())
    } else if request_line.starts_with("POST /poll") {
        // What the screen reader would be told to do (`Native.screenPoll`).
        ("application/json", digital_wellbeing_phone::screen::poll())
    } else if request_line.starts_with("POST /call") {
        let request: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
        let method = request["method"].as_str().unwrap_or_default();
        let params = request["params"].as_str().unwrap_or("{}");
        (
            "application/json",
            digital_wellbeing_phone::call(method, params),
        )
    } else {
        ("text/html; charset=utf-8", page())
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
        reply.len()
    )
}

fn main() {
    let port: u16 = std::env::args()
        .nth(1)
        .and_then(|argument| argument.parse().ok())
        .unwrap_or(8790);
    let root = std::env::temp_dir().join(format!("dw_phone_preview_{port}"));
    let _ = std::fs::remove_dir_all(&root);
    let server = Arc::new(sync::server::SyncServer::new(root.join("server")));
    std::thread::spawn(move || server.serve(port + 1));
    digital_wellbeing_phone::start(&root.join("phone"), "preview").expect("the phone started");
    println!(
        "page: http://127.0.0.1:{port}/   sync server: 127.0.0.1:{}   files: {}",
        port + 1,
        root.display()
    );
    let listener = TcpListener::bind(("127.0.0.1", port)).expect("the port is free");
    for stream in listener.incoming().flatten() {
        std::thread::spawn(move || {
            let _ = answer(stream);
        });
    }
}
