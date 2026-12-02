//! Local live investigation GUI daemon.
//!
//! `lore gui <folder>` watches a source tree, runs Lore scans on change, and
//! streams compact evidence deltas to a local web UI. Lore remains the only
//! source of truth; this module only reads snapshots and serves them.

use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use lore_ir::ContentHash;
use serde_json::{json, Value};

use crate::error::CliError;

const SIGMA_JS: &str = include_str!("../assets/sigma.min.js");
const GRAPHOLOGY_JS: &str = include_str!("../assets/graphology.umd.min.js");
const GUI_JS: &str = include_str!("../assets/gui.js");

fn gui_home() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".lore").join("gui")
}

fn pid_file() -> PathBuf {
    gui_home().join("daemon.pid")
}
fn port_file() -> PathBuf {
    gui_home().join("daemon.port")
}

fn write_pid(port: u16) -> std::io::Result<()> {
    fs::create_dir_all(gui_home())?;
    fs::write(pid_file(), std::process::id().to_string())?;
    fs::write(port_file(), port.to_string())
}

fn remove_pid() {
    let _ = fs::remove_file(pid_file());
    let _ = fs::remove_file(port_file());
}

fn running_pid() -> Option<u32> {
    let text = fs::read_to_string(pid_file()).ok()?;
    let pid: u32 = text.trim().parse().ok()?;
    // A stale PID file must not block a fresh daemon.
    if pid == std::process::id() {
        return None;
    }
    match fs::read_to_string(format!("/proc/{pid}/stat")) {
        Ok(_) => Some(pid),
        Err(_) => {
            // Windows: check via a loopback probe on the recorded port instead.
            if let Ok(port_text) = fs::read_to_string(port_file()) {
                if let Ok(port) = port_text.trim().parse::<u16>() {
                    if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                        return Some(pid);
                    }
                }
            }
            None
        }
    }
}

pub(crate) fn gui_status() -> Result<(), CliError> {
    match running_pid() {
        Some(pid) => {
            let port = fs::read_to_string(port_file()).unwrap_or_default();
            println!("daemon running pid={pid} port={}", port.trim());
            println!("url=http://127.0.0.1:{}/", port.trim());
        }
        None => println!("daemon not running"),
    }
    Ok(())
}

pub(crate) fn gui_stop() -> Result<(), CliError> {
    match running_pid() {
        None => println!("daemon not running"),
        Some(pid) => {
            #[cfg(windows)]
            {
                let _ = std::process::Command::new("taskkill")
                    .args(["/PID", &pid.to_string(), "/F"])
                    .status();
            }
            #[cfg(not(windows))]
            {
                let _ = std::process::Command::new("kill")
                    .arg(pid.to_string())
                    .status();
            }
            remove_pid();
            println!("daemon stopped pid={pid}");
        }
    }
    Ok(())
}

/// Percent-decode a query-string path. Browser `encodeURIComponent` escapes
/// more than spaces and backslashes; a hand-written replacement table silently
/// breaks folders with `#`, `&`, accented letters or other UTF-8 names.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = &input[i + 1..i + 3];
            if let Ok(value) = u8::from_str_radix(hex, 16) {
                out.push(value);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Find the case previously opened for this root so a restart restores the
/// operator's project name, target file and notes instead of inventing a new one.
fn find_case_for_root(root: &Path) -> Option<(String, Value)> {
    let entries = fs::read_dir(cases_dir()).ok()?;
    let wanted = root.to_string_lossy().to_string();
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Some(value) = fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            if value["root"].as_str() == Some(wanted.as_str()) {
                return Some((value["name"].as_str().unwrap_or("case").to_string(), value));
            }
        }
    }
    None
}

/// Cases live outside the per-process session directory: a restart must not
/// erase the operator's projects or notes. Local-first, no network.
fn cases_dir() -> PathBuf {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    home.join(".lore").join("gui").join("cases")
}

fn case_file(name: &str) -> PathBuf {
    cases_dir().join(format!("{}.json", ContentHash::from_content(name).as_str()))
}

fn load_case(name: &str) -> Value {
    fs::read_to_string(case_file(name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({"name": name, "root": "", "target": null, "notes": []}))
}

struct State {
    snapshot: String,
    graph_hash: String,
    revision: u64,
    events: Vec<String>,
    folder: String,
    session: String,
    case_name: String,
    target: Option<String>,
}

fn project(snapshot: &Value) -> Value {
    let units = snapshot
        .get("units")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let evidence = snapshot
        .get("call_evidence")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut ghost_by_caller: std::collections::BTreeMap<String, usize> =
        std::collections::BTreeMap::new();
    let mut degree: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    let mut nodes = Vec::new();
    let mut edges = Vec::new();
    let mut absent = Vec::new();
    for u in &units {
        let id = u.get("id").and_then(Value::as_str).unwrap_or("");
        let kind = u.get("kind").and_then(Value::as_str).unwrap_or("");
        let label = u.get("name").and_then(Value::as_str).unwrap_or("");
        let file = u.get("file_path").and_then(Value::as_str).unwrap_or("");
        let size = match kind {
            "file" => 6,
            "module" => 5,
            "impl" | "trait" | "struct" => 7,
            _ => 4,
        };
        nodes.push(json!({
            "id": id, "label": label, "kind": kind, "file": file, "size": size,
            "depth": file.split('/').count(),
            "degree": degree.get(id).copied().unwrap_or(0),
            "ghost": ghost_by_caller.get(id).copied().unwrap_or(0),
        }));
    }
    for e in &evidence {
        let from = e.get("from").and_then(Value::as_str).unwrap_or("");
        let callee = e.get("callee").and_then(Value::as_str).unwrap_or("");
        let decision = e.get("decision").and_then(Value::as_str).unwrap_or("");
        let resolution = e.get("resolution").and_then(Value::as_str).unwrap_or("");
        let fact_link = e.get("fact_link").and_then(Value::as_str).unwrap_or("");
        let lookups = e.get("lookups").cloned().unwrap_or(json!([]));
        if e.get("edge_added")
            .and_then(Value::as_bool)
            .unwrap_or(false)
        {
            if let Some(to) = e.get("to").and_then(Value::as_str) {
                *degree.entry(from.to_string()).or_insert(0) += 1;
                *degree.entry(to.to_string()).or_insert(0) += 1;
                edges.push(json!({
                    "from": from, "to": to, "callee": callee, "decision": decision,
                    "resolution": resolution, "fact_link": fact_link, "lookups": lookups,
                    "receiver": e.get("receiver").cloned().unwrap_or(json!(null)),
                    "receiver_source": e.get("receiver_source").cloned().unwrap_or(json!(null)),
                    "receiver_type": e.get("receiver_type").cloned().unwrap_or(json!(null)),
                    "candidates": e.get("candidates").cloned().unwrap_or(json!([])),
                    "proxy_candidates": e.get("proxy_candidates").cloned().unwrap_or(json!([])),
                    "qualifiers": e.get("qualifiers").cloned().unwrap_or(json!([])),
                    "crate_source": e.get("crate_source").cloned().unwrap_or(json!(null)),
                    "caller_crate": e.get("caller_crate").cloned().unwrap_or(json!(null)),
                    "target_crate": e.get("target_crate").cloned().unwrap_or(json!(null)),
                    "is_field_call": e.get("is_field_call").cloned().unwrap_or(json!(false)),
                    "edge_added": e.get("edge_added").cloned().unwrap_or(json!(false)),
                    "refusal_code": e.get("refusal_code").cloned().unwrap_or(json!(null)),
                    "missing_fact": e.get("missing_fact").cloned().unwrap_or(json!(null)),
                    "explain": e.get("explain").cloned().unwrap_or(json!(null)),
                }));
                continue;
            }
        }
        *ghost_by_caller.entry(from.to_string()).or_insert(0) += 1;
        absent.push(json!({
            "from": from, "callee": callee, "decision": decision,
            "resolution": resolution, "fact_link": fact_link, "lookups": lookups,
            "receiver": e.get("receiver").cloned().unwrap_or(json!(null)),
            "receiver_source": e.get("receiver_source").cloned().unwrap_or(json!(null)),
            "receiver_type": e.get("receiver_type").cloned().unwrap_or(json!(null)),
            "candidates": e.get("candidates").cloned().unwrap_or(json!([])),
            "proxy_candidates": e.get("proxy_candidates").cloned().unwrap_or(json!([])),
            "qualifiers": e.get("qualifiers").cloned().unwrap_or(json!([])),
            "crate_source": e.get("crate_source").cloned().unwrap_or(json!(null)),
            "caller_crate": e.get("caller_crate").cloned().unwrap_or(json!(null)),
            "target_crate": e.get("target_crate").cloned().unwrap_or(json!(null)),
            "is_field_call": e.get("is_field_call").cloned().unwrap_or(json!(false)),
            "edge_added": e.get("edge_added").cloned().unwrap_or(json!(false)),
            "refusal_code": e.get("refusal_code").cloned().unwrap_or(json!(null)),
            "missing_fact": e.get("missing_fact").cloned().unwrap_or(json!(null)),
            "explain": e.get("explain").cloned().unwrap_or(json!(null)),
        }));
    }
    // Degrees and ghost counts are known only after the evidence pass; patch
    // them into the already-built node records before emitting the projection.
    for node in &mut nodes {
        let id = node["id"].as_str().unwrap_or("").to_string();
        if let Some(obj) = node.as_object_mut() {
            obj.insert(
                "degree".to_string(),
                json!(degree.get(&id).copied().unwrap_or(0)),
            );
            obj.insert(
                "ghost".to_string(),
                json!(ghost_by_caller.get(&id).copied().unwrap_or(0)),
            );
        }
    }
    json!({
        "schema_version": 1,
        "graph_hash": snapshot.get("graph_hash").and_then(Value::as_str).unwrap_or(""),
        "calls_edges": snapshot.get("calls_edges").and_then(Value::as_u64).unwrap_or(0),
        "unit_count": snapshot.get("unit_count").and_then(Value::as_u64).unwrap_or(0),
        "provenance": snapshot.get("provenance").cloned().unwrap_or(json!({})),
        "governance": snapshot.get("gui_governance").cloned().unwrap_or(json!({})),
        "project_roots": snapshot.get("project_roots").cloned().unwrap_or(json!([])),
        "frontends": snapshot.get("frontends").cloned().unwrap_or(json!([])),
        "build_context": snapshot.get("build_context").cloned().unwrap_or(json!({})),
        "architecture_hash": snapshot.get("architecture_hash").and_then(Value::as_str).unwrap_or(""),
        "constitution_digest": snapshot.get("constitution_digest").and_then(Value::as_str).unwrap_or(""),
        "constitution_version": snapshot.get("constitution_version").and_then(Value::as_u64).unwrap_or(0),
        "unsafe_items": snapshot.get("unsafe_items").and_then(Value::as_u64).unwrap_or(0),
        "partial_files": snapshot.get("partial_files").cloned().unwrap_or(json!([])),
        "reasons": snapshot.get("reasons").and_then(Value::as_u64).unwrap_or(0),
        "package_edges": snapshot.get("package_dependency_edge_count").and_then(Value::as_u64).unwrap_or(0),
        "hotspots": snapshot.get("hotspots").cloned().unwrap_or(json!([])),
        "nodes": nodes, "edges": edges, "absent": absent,
    })
}

fn cli_json(args: &[&std::ffi::OsStr]) -> Option<Value> {
    let exe = std::env::current_exe().ok()?;
    let out = Command::new(exe).args(args).output().ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

fn governance(session: &Path) -> Value {
    let snap = session.join("snapshot.json").to_string_lossy().to_string();
    let mem = session.join("memory").to_string_lossy().to_string();
    let a = std::ffi::OsStr::new(&snap);
    let m = std::ffi::OsStr::new(&mem);
    let rules = cli_json(&[
        std::ffi::OsStr::new("rules"),
        a,
        std::ffi::OsStr::new("--json"),
    ])
    .unwrap_or(json!({}));
    let policy = cli_json(&[
        std::ffi::OsStr::new("policy"),
        a,
        std::ffi::OsStr::new("--json"),
    ])
    .unwrap_or(json!({}));
    let drift = cli_json(&[
        std::ffi::OsStr::new("drift"),
        std::ffi::OsStr::new("--memory"),
        m,
        std::ffi::OsStr::new("--json"),
    ])
    .unwrap_or(json!({}));
    json!({ "rules": rules, "policy": policy, "drift": drift })
}

fn diff(prev: &Value, next: &Value) -> Value {
    let ids = |v: &Value| -> BTreeSet<String> {
        v.get("nodes")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|n| n["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    let keys = |v: &Value| -> BTreeSet<String> {
        v.get("edges")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|e| {
                        Some(format!(
                            "{}>{}>{}",
                            e["from"].as_str()?,
                            e["to"].as_str()?,
                            e["callee"].as_str()?
                        ))
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let pids = ids(prev);
    let nids = ids(next);
    let pkeys = keys(prev);
    let nkeys = keys(next);
    json!({
        "added_units": nids.difference(&pids).collect::<Vec<_>>().len(),
        "removed_units": pids.difference(&nids).collect::<Vec<_>>().len(),
        "added_edges": nkeys.difference(&pkeys).collect::<Vec<_>>().len(),
        "removed_edges": pkeys.difference(&nkeys).collect::<Vec<_>>().len(),
    })
}

fn fingerprint(folder: &Path) -> String {
    let mut files: Vec<PathBuf> = Vec::new();
    collect(folder, &mut files, 0);
    files.sort();
    let mut payload = String::new();
    for f in files {
        if let Ok(text) = fs::read_to_string(&f) {
            let rel = f.strip_prefix(folder).unwrap_or(&f).to_string_lossy();
            payload.push_str(&format!(
                "{}:{}\n",
                rel,
                ContentHash::from_content(&text).as_str()
            ));
        }
    }
    ContentHash::from_content(&payload).as_str().to_string()
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    if depth > 12 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    paths.sort();
    for p in paths {
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with('.') || name == "target" || name == "game" {
            continue;
        }
        if p.is_dir() {
            collect(&p, out, depth + 1);
        } else if p.extension().and_then(|e| e.to_str()) == Some("rs")
            || name == "Cargo.toml"
            || name == "lore.toml"
        {
            out.push(p);
        }
    }
}

fn scan_folder(folder: &Path, session: &Path, target: Option<&Path>) -> Result<Value, CliError> {
    fs::create_dir_all(session)?;
    let snap = session.join("snapshot.json");
    let cache = session.join("cache");
    // A persisted target may be relative ("src/lib.rs"). Resolve it against
    // the case root before scanning, otherwise the identity check rejects it
    // and the GUI silently shows an empty graph.
    let owned_target = target.map(|t| {
        if t.is_absolute() {
            t.to_path_buf()
        } else {
            folder.join(t)
        }
    });
    let scan_path = owned_target.as_deref().unwrap_or(folder);
    crate::scan::run_scan(
        scan_path,
        &crate::scan::ScanOptions {
            root: Some(folder),
            json: false,
            verbose: false,
            max_hotspots: 8,
            out: Some(&snap),
            all_rs: false,
            memory: Some(&session.join("memory")),
            cache_dir: Some(&cache),
            goos: None,
            goarch: None,
            go_tags: &[],
        },
    )?;
    let text = fs::read_to_string(&snap)?;
    let mut value: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(snap.to_string_lossy().to_string(), e.to_string()))?;
    if let Some(map) = value.as_object_mut() {
        map.insert("gui_governance".to_string(), governance(session));
    }
    Ok(value)
}

fn html() -> &'static str {
    include_str!("../assets/gui.html")
}

fn respond(stream: &mut TcpStream, status: &str, body: &[u8], content_type: &str) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body);
}

fn read_request(stream: &mut TcpStream) -> (String, String, Vec<u8>) {
    let mut buf = [0u8; 16384];
    let n = stream.read(&mut buf).unwrap_or(0);
    let text = String::from_utf8_lossy(&buf[..n]).to_string();
    let header_end = text.find("\r\n\r\n").map(|i| i + 4).unwrap_or(n);
    let mut lines = text[..header_end].split("\r\n");
    let request_line = lines.next().unwrap_or("").to_string();
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let path = parts.next().unwrap_or("/").to_string();
    // Keep the bytes after the header terminator: the POST body frequently
    // arrives in the same TCP read. Dropping them made read_exact block forever.
    let mut body = buf[header_end.min(n)..n].to_vec();
    let mut declared = 0usize;
    for line in text[..header_end].split("\r\n") {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            declared = v.trim().parse().unwrap_or(0);
        }
    }
    while body.len() < declared {
        let mut extra = [0u8; 4096];
        let m = stream.read(&mut extra).unwrap_or(0);
        if m == 0 {
            break;
        }
        body.extend_from_slice(&extra[..m]);
    }
    (method, path, body)
}

fn ctrlc_handler() -> std::io::Result<()> {
    // Best-effort: remove our PID file when the process exits. A stale file is
    // also tolerated by running_pid() (port probe), so no signal crate needed.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(pid_file(), std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

pub(crate) fn run_gui(folder: &Path, port: u16) -> Result<(), CliError> {
    if !folder.is_dir() {
        return Err(CliError::PathNotFound(folder.to_string_lossy().to_string()));
    }
    let session = std::env::temp_dir().join(format!(
        "lore-gui-{}-{}",
        std::process::id(),
        ContentHash::from_content(&folder.to_string_lossy()).as_str()
    ));
    let restored = find_case_for_root(folder);
    let case_name = restored
        .as_ref()
        .map(|(n, _)| n.clone())
        .unwrap_or_else(|| {
            folder
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("case")
                .to_string()
        });
    if restored.is_none() {
        let name = folder
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("case")
            .to_string();
        let fresh = json!({"name": name, "root": folder.to_string_lossy().to_string(),
            "target": null, "notes": []});
        let _ = fs::create_dir_all(cases_dir());
        let _ = fs::write(case_file(&name), fresh.to_string());
    }
    let target = restored
        .as_ref()
        .and_then(|(_, c)| c["target"].as_str())
        .map(PathBuf::from);
    let initial = scan_folder(folder, &session, target.as_deref())?;
    let initial_projection = project(&initial);
    let state = Arc::new(Mutex::new(State {
        snapshot: initial_projection.to_string(),
        graph_hash: initial
            .get("graph_hash")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        revision: 1,
        events: Vec::new(),
        folder: folder.to_string_lossy().to_string(),
        session: session.to_string_lossy().to_string(),
        case_name,
        target: target.map(|p| p.to_string_lossy().to_string()),
    }));
    let senders: Arc<Mutex<Vec<Sender<String>>>> = Arc::new(Mutex::new(Vec::new()));

    // Watcher thread: fingerprint -> rescan -> broadcast compact event.
    let watch_folder = folder.to_path_buf();
    let watch_session = session.clone();
    let watch_state = Arc::clone(&state);
    let watch_senders = Arc::clone(&senders);
    thread::spawn(move || {
        let mut current_folder = watch_folder.clone();
        let mut last = fingerprint(&current_folder);
        loop {
            thread::sleep(Duration::from_millis(900));
            let (next_folder, next_target) = {
                let s = watch_state.lock().expect("state lock");
                (
                    PathBuf::from(&s.folder),
                    s.target.clone().map(PathBuf::from),
                )
            };
            if next_folder != current_folder {
                current_folder = next_folder;
                // Force a rescan on the next tick instead of treating the new
                // folder as already-seen.
                last = String::new();
                continue;
            }
            let now = format!(
                "{}:{}",
                fingerprint(&current_folder),
                next_target.as_deref().map(fingerprint).unwrap_or_default()
            );
            if now == last {
                continue;
            }
            last = now;
            match scan_folder(&current_folder, &watch_session, next_target.as_deref()) {
                Ok(snap) => {
                    let p = project(&snap);
                    let hash = snap
                        .get("graph_hash")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let (changed, event) = {
                        let mut s = watch_state.lock().expect("state lock");
                        let prev: Value = serde_json::from_str(&s.snapshot).unwrap_or(json!({}));
                        let delta = diff(&prev, &p);
                        // Evidence can change while graph_hash stays identical
                        // (resolution, refusals, lookups). Always publish.
                        let changed = s.graph_hash != hash || prev != p;
                        s.graph_hash = hash.clone();
                        s.snapshot = p.to_string();
                        s.revision += 1;
                        let event = json!({
                            "type": "scan",
                            "revision": s.revision,
                            "graph_hash": hash,
                            "calls_edges": snap.get("calls_edges").and_then(Value::as_u64).unwrap_or(0),
                            "units": snap.get("unit_count").and_then(Value::as_u64).unwrap_or(0),
                            "delta": delta,
                        }).to_string();
                        s.events.push(event.clone());
                        (changed, event)
                    };
                    if changed {
                        let mut guard = watch_senders.lock().expect("senders lock");
                        guard.retain(|tx| tx.send(format!("data: {event}\n\n")).is_ok());
                    }
                }
                Err(err) => {
                    let mut guard = watch_senders.lock().expect("senders lock");
                    guard.retain(|tx| {
                        let msg = format!(
                            "data: {{\"type\":\"error\",\"message\":{}}}\n\n",
                            json!(err.to_string())
                        );
                        tx.send(msg).is_ok()
                    });
                }
            }
        }
    });

    let listener = TcpListener::bind(("127.0.0.1", port))?;
    write_pid(port)?;
    let _ = ctrlc_handler();
    println!("LORE GUI  http://127.0.0.1:{port}/");
    println!("watching  {}", folder.display());

    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        let s = Arc::clone(&state);
        let tx = Arc::clone(&senders);
        thread::spawn(move || handle_stream(stream, s, tx));
    }
    Ok(())
}

fn handle_stream(
    mut stream: TcpStream,
    state: Arc<Mutex<State>>,
    senders: Arc<Mutex<Vec<Sender<String>>>>,
) {
    let (method, path, request_body) = read_request(&mut stream);
    if path == "/" || path == "/index.html" {
        let body = html();
        respond(
            &mut stream,
            "200 OK",
            body.as_bytes(),
            "text/html; charset=utf-8",
        );
    } else if path == "/gui.js" {
        respond(
            &mut stream,
            "200 OK",
            GUI_JS.as_bytes(),
            "application/javascript",
        );
    } else if path == "/graphology.js" {
        respond(
            &mut stream,
            "200 OK",
            GRAPHOLOGY_JS.as_bytes(),
            "application/javascript",
        );
    } else if path == "/sigma.js" {
        respond(
            &mut stream,
            "200 OK",
            SIGMA_JS.as_bytes(),
            "application/javascript",
        );
    } else if path == "/api/snapshot" {
        let body = state.lock().expect("state lock").snapshot.clone();
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path == "/events" {
        let (tx, rx) = mpsc::channel();
        {
            let mut guard = senders.lock().expect("senders lock");
            guard.push(tx);
        }
        let header = b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
        let _ = stream.write_all(header);
        // Send an immediate event so EventSource fires `message` (and the
        // UI can confirm the stream) even before the first file change.
        let _ = stream.write_all(b"data: {\"type\":\"hello\"}\n\n");
        loop {
            match rx.recv_timeout(Duration::from_secs(15)) {
                Ok(msg) => {
                    if stream.write_all(msg.as_bytes()).is_err() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if stream.write_all(b": keepalive\n\n").is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    } else if path == "/api/open" && method == "POST" {
        let value: Value = serde_json::from_slice(&request_body).unwrap_or(json!({}));
        if let Some(p) = value.get("path").and_then(Value::as_str) {
            let candidate = PathBuf::from(p);
            if candidate.is_dir() {
                let name = value
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("case")
                    .to_string();
                let target = value
                    .get("target")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let resolved_target = target.as_ref().map(|t| {
                    let raw = PathBuf::from(t);
                    if raw.is_absolute() {
                        raw
                    } else {
                        candidate.join(raw)
                    }
                });
                if resolved_target.as_ref().is_some_and(|p| !p.is_file()) {
                    let bad = b"{\"ok\":false,\"error\":\"target file not found\"}";
                    respond(&mut stream, "400 Bad Request", bad, "application/json");
                    return;
                }
                let mut guard = state.lock().expect("state lock");
                guard.folder = candidate.to_string_lossy().to_string();
                guard.case_name = name.clone();
                guard.target = target.clone();
                let mut case = load_case(&name);
                case["name"] = json!(name.clone());
                case["root"] = json!(guard.folder.clone());
                case["target"] = json!(target);
                let _ = fs::create_dir_all(cases_dir());
                let _ = fs::write(case_file(&name), case.to_string());
                let ok = json!({"ok": true, "folder": guard.folder.clone(), "name": guard.case_name.clone(), "target": guard.target.clone()}).to_string();
                drop(guard);
                respond(&mut stream, "200 OK", ok.as_bytes(), "application/json");
                return;
            }
        }
        let bad = b"{\"ok\":false}";
        respond(&mut stream, "400 Bad Request", bad, "application/json");
    } else if path.starts_with("/api/rootfor?path=") {
        let raw = path.trim_start_matches("/api/rootfor?path=");
        let decoded = percent_decode(raw);
        let mut current = PathBuf::from(decoded);
        let mut root = current
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| current.clone());
        let mut workspace_root: Option<PathBuf> = None;
        for _ in 0..10 {
            let manifest = current.join("Cargo.toml");
            if manifest.is_file() {
                root = current.clone();
                if fs::read_to_string(&manifest)
                    .map(|t| t.contains("[workspace]"))
                    .unwrap_or(false)
                {
                    workspace_root = Some(current.clone());
                }
            }
            match current.parent() {
                Some(p) => current = p.to_path_buf(),
                None => break,
            }
        }
        if let Some(ws) = workspace_root {
            root = ws;
        }
        let body = json!({"root": root.to_string_lossy().to_string()}).to_string();
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path == "/api/health" {
        let st = state.lock().expect("state lock");
        let body = json!({
            "ok": true, "revision": st.revision, "graph_hash": st.graph_hash,
            "folder": st.folder, "case": st.case_name,
        })
        .to_string();
        drop(st);
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path.starts_with("/api/browse?path=") {
        let raw = path.trim_start_matches("/api/browse?path=");
        let decoded = percent_decode(raw);
        let start = if decoded.is_empty() {
            std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default())
        } else {
            PathBuf::from(decoded)
        };
        let mut entries = Vec::new();
        if let Ok(read) = fs::read_dir(&start) {
            let mut items: Vec<PathBuf> = read.filter_map(|e| e.ok().map(|e| e.path())).collect();
            items.sort();
            for item in items {
                let name = item
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("")
                    .to_string();
                // Windows exposes legacy junction points (Application Data,
                // Cookies, Local Settings, localized "Mes documents"...) as
                // directories. They are not projects: hide them and any
                // symlink/reparse path so the browser shows real folders.
                let junk = [
                    "application data",
                    "cookies",
                    "local settings",
                    "menu démarrer",
                    "mes documents",
                    "modèles",
                    "voisinage d'impression",
                    "voisinage réseau",
                    "recent",
                    "sendto",
                    "intelgraphicsprofiles",
                    "contacts",
                    "links",
                    "saved games",
                    "favorites",
                    "searches",
                ];
                if name.starts_with('.')
                    || name == "target"
                    || name == "game"
                    || junk.contains(&name.to_ascii_lowercase().as_str())
                {
                    continue;
                }
                if fs::symlink_metadata(&item)
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
                    continue;
                }
                let is_dir = item.is_dir();
                let is_rs = item.extension().and_then(|e| e.to_str()) == Some("rs");
                if is_dir || is_rs {
                    entries.push(json!({
                        "name": name,
                        "path": item.to_string_lossy().to_string(),
                        "dir": is_dir,
                        "rs": is_rs,
                    }));
                }
            }
        }
        let body = json!({
            "path": start.to_string_lossy().to_string(),
            "entries": entries,
        })
        .to_string();
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path.starts_with("/api/unit?id=") {
        let id = path.trim_start_matches("/api/unit?id=").to_string();
        let session = state.lock().expect("state lock").session.clone();
        let snap_path = Path::new(&session).join("snapshot.json");
        let mem_path = Path::new(&session).join("memory");
        let snap_text = fs::read_to_string(&snap_path).unwrap_or_default();
        let snap: Value = serde_json::from_str(&snap_text).unwrap_or(json!({}));
        let unit = snap
            .get("units")
            .and_then(Value::as_array)
            .and_then(|a| a.iter().find(|u| u["id"].as_str() == Some(id.as_str())))
            .cloned()
            .unwrap_or(json!({}));
        let os_id = std::ffi::OsStr::new(&id);
        let mem_s = mem_path.to_string_lossy().to_string();
        let snap_s = snap_path.to_string_lossy().to_string();
        let os_mem = std::ffi::OsStr::new(&mem_s);
        let os_snap = std::ffi::OsStr::new(&snap_s);
        let history = cli_json(&[
            std::ffi::OsStr::new("history"),
            os_id,
            std::ffi::OsStr::new("--memory"),
            os_mem,
            std::ffi::OsStr::new("--json"),
        ])
        .unwrap_or(json!({}));
        let why_unit = cli_json(&[
            std::ffi::OsStr::new("why"),
            std::ffi::OsStr::new("--unit"),
            os_id,
            std::ffi::OsStr::new("--memory"),
            os_mem,
            std::ffi::OsStr::new("--json"),
        ])
        .unwrap_or(json!({}));
        let why_calls = cli_json(&[
            std::ffi::OsStr::new("why"),
            std::ffi::OsStr::new("--from"),
            os_id,
            std::ffi::OsStr::new("--snapshot"),
            os_snap,
            std::ffi::OsStr::new("--json"),
        ])
        .unwrap_or(json!({}));
        let body = json!({
            "unit": unit, "history": history, "why": why_unit, "calls": why_calls
        })
        .to_string();
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path == "/api/case" && method == "GET" {
        let name = state.lock().expect("state lock").case_name.clone();
        let body = load_case(&name).to_string();
        respond(&mut stream, "200 OK", body.as_bytes(), "application/json");
    } else if path == "/api/case" && method == "POST" {
        let name = state.lock().expect("state lock").case_name.clone();
        let mut persisted = load_case(&name);
        if let (Some(obj), Some(incoming)) = (
            persisted.as_object_mut(),
            serde_json::from_slice::<Value>(&request_body).ok(),
        ) {
            if let Some(notes) = incoming.get("notes") {
                obj.insert("notes".to_string(), notes.clone());
            }
        }
        let _ = fs::create_dir_all(cases_dir());
        let _ = fs::write(case_file(&name), persisted.to_string());
        respond(&mut stream, "200 OK", b"{\"ok\":true}", "application/json");
    } else {
        respond(&mut stream, "404 Not Found", b"not found", "text/plain");
    }
}
