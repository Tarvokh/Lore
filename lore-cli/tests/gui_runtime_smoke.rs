//! Runtime smoke for the local Lore GUI daemon.
//!
//! This is not a browser test; it verifies the live HTTP/SSE contract that the
//! frontend depends on: health, snapshot, case round-trip, and initial SSE event.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

fn free_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    let port = l.local_addr().expect("addr").port();
    drop(l);
    port
}

fn http_request(port: u16, req: &str) -> String {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");
    stream.write_all(req.as_bytes()).expect("write");
    stream.shutdown(std::net::Shutdown::Write).ok();
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).to_string()
}

fn http_body(resp: &str) -> &str {
    resp.split("\r\n\r\n").nth(1).unwrap_or("")
}

fn wait_health(port: u16, child: &mut Child) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().expect("try_wait") {
            panic!("gui exited early: {status}");
        }
        if let Ok(mut stream) = TcpStream::connect(("127.0.0.1", port)) {
            let req = format!(
                "GET /api/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(req.as_bytes());
            let _ = stream.shutdown(std::net::Shutdown::Write);
            let mut buf = String::new();
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let _ = stream.read_to_string(&mut buf);
            if buf.contains("200") && buf.contains("\"ok\":true") {
                return;
            }
        }
        thread::sleep(Duration::from_millis(200));
    }
    panic!("gui health endpoint did not become ready on port {port}");
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn gui_serves_snapshot_case_and_sse() {
    let tmp = std::env::temp_dir().join(format!(
        "lore_gui_smoke_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(tmp.join("src")).expect("mkdir");
    std::fs::write(
        tmp.join("Cargo.toml"),
        "[package]\nname='demo'\nversion='0.1.0'\nedition='2021'\n",
    )
    .expect("cargo");
    std::fs::write(
        tmp.join("src/lib.rs"),
        "pub struct A;\nimpl A { pub fn run(&self) {} }\npub fn caller(a: A) { a.run(); }\n",
    )
    .expect("src");

    let port = free_port();
    let child = Command::new(env!("CARGO_BIN_EXE_lore"))
        .arg("gui")
        .arg(&tmp)
        .arg("--port")
        .arg(port.to_string())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn gui");
    let mut child = ChildGuard(child);
    wait_health(port, &mut child.0);

    let snap = http_request(
        port,
        &format!(
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    );
    assert!(snap.contains("200"), "snapshot not 200: {snap}");
    let snap_body = http_body(&snap);
    let snap_json: serde_json::Value = serde_json::from_str(snap_body).expect("snapshot json");
    assert!(snap_json["unit_count"].as_u64().unwrap_or(0) > 0);

    let case_body = serde_json::json!({ "notes": "smoke-note" }).to_string();
    let case_req = format!(
        "POST /api/case HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        case_body.len(),
        case_body
    );
    let case_resp = http_request(port, &case_req);
    assert!(case_resp.contains("200"), "case write failed: {case_resp}");

    let case_get = http_request(
        port,
        &format!("GET /api/case HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    );
    assert!(
        case_get.contains("smoke-note"),
        "case not persisted: {case_get}"
    );

    // SSE: read first event block from /events.
    let mut sse = TcpStream::connect(("127.0.0.1", port)).expect("sse connect");
    sse.set_read_timeout(Some(Duration::from_secs(10)))
        .expect("timeout");
    let sse_req = format!("GET /events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAccept: text/event-stream\r\nConnection: close\r\n\r\n");
    sse.write_all(sse_req.as_bytes()).expect("sse write");
    let mut buf = [0u8; 4096];
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match sse.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.push_str(&String::from_utf8_lossy(&buf[..n]));
                if out.contains("data:") {
                    break;
                }
            }
            Err(e)
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                break
            }
            Err(_) => break,
        }
    }
    assert!(
        out.contains("event:") || out.contains("data:"),
        "no SSE event: {out}"
    );

    drop(child);
    let _ = std::fs::remove_dir_all(&tmp);
}
