//! Contract for the read-only topology viewer.
//!
//! The viewer is a projection of scan JSON. It must stay deterministic,
//! self-contained (no network, no clock, no randomness in layout), and must
//! never mutate the snapshot it reads.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

fn fixture() -> PathBuf {
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "lore_topology_{}_{}_{}",
        "contract",
        std::process::id(),
        seq
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).expect("create fixture dir");
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"topo_fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write manifest");
    fs::write(
        dir.join("src").join("lib.rs"),
        r#"
pub struct A;
impl A { pub fn ping(&self) {} }
pub fn caller(a: A) { a.ping(); }
pub fn missing(a: A) { a.gone(); }
"#,
    )
    .expect("write source");
    dir
}

fn lore(args: &[&std::path::Path]) -> std::process::Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_lore"));
    for a in args {
        cmd.arg(a);
    }
    cmd.output().expect("run lore")
}

#[test]
fn topology_output_is_deterministic_and_self_contained() {
    let dir = fixture();
    let snap = dir.join("scan.json");
    let root_arg = dir.as_path();
    let scan_args: Vec<&std::path::Path> = vec![
        std::path::Path::new("scan"),
        std::path::Path::new("--root"),
        root_arg,
        root_arg,
        std::path::Path::new("--max-hotspots"),
        std::path::Path::new("0"),
        std::path::Path::new("--out"),
        snap.as_path(),
    ];
    let out = lore(&scan_args);
    assert!(
        out.status.success(),
        "scan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let h1 = dir.join("one.html");
    let h2 = dir.join("two.html");
    let cmd1: Vec<&std::path::Path> = vec![
        std::path::Path::new("topology"),
        snap.as_path(),
        std::path::Path::new("--out"),
        h1.as_path(),
    ];
    let cmd2: Vec<&std::path::Path> = vec![
        std::path::Path::new("topology"),
        snap.as_path(),
        std::path::Path::new("--out"),
        h2.as_path(),
    ];
    assert!(lore(&cmd1).status.success());
    assert!(lore(&cmd2).status.success());
    let a = fs::read(&h1).expect("read html one");
    let b = fs::read(&h2).expect("read html two");
    assert_eq!(a, b, "topology HTML must be byte-identical across runs");

    let text = String::from_utf8(a).expect("utf8 html");
    assert!(text.contains("<canvas"), "viewer must use a canvas");
    assert!(
        text.contains("id=\"lore-data\""),
        "embedded projection missing"
    );
    for forbidden in ["http://", "https://", "Date.now", "Math.random", "cdn."] {
        assert!(
            !text.contains(forbidden),
            "viewer must not contain {forbidden}"
        );
    }

    // The embedded projection must carry the three proof layers plus evidence.
    let start = text.find(">").unwrap_or(0);
    let tag_end = text.find("<script id=\"lore-data\"").unwrap_or(0);
    assert!(tag_end > start);
    let open = text[tag_end..].find(">").unwrap_or(0) + tag_end + 1;
    let close = text[open..].find("</script>").unwrap_or(0) + open;
    let payload = &text[open..close];
    let value: serde_json::Value = serde_json::from_str(payload).expect("valid embedded JSON");
    let nodes = value["nodes"].as_array().expect("nodes");
    let edges = value["edges"].as_array().expect("edges");
    assert!(!nodes.is_empty() && !edges.is_empty());
    assert!(value["evidence"].as_array().is_some_and(|a| !a.is_empty()));
    assert!(value["graph_hash"].as_str().is_some_and(|h| h.len() == 64));

    // Hierarchy: root -> package -> file -> unit, with containment edges.
    assert!(nodes.iter().any(|n| n["depth"] == 0 && n["id"] == "root"));
    assert!(nodes.iter().any(|n| n["depth"] == 1));
    assert!(nodes.iter().any(|n| n["depth"] == 2));
    assert!(nodes.iter().any(|n| n["depth"] == 3));
    assert!(edges.iter().any(|e| e["kind"] == "contains"));
    assert!(edges.iter().any(|e| e["kind"] == "Calls"));
    assert!(nodes
        .iter()
        .filter(|n| n["depth"] == 2)
        .any(|n| nodes.iter().any(|c| c["parent"] == n["id"])));

    // Reading the snapshot must not modify it.
    let before = fs::read(&snap).expect("snapshot before");
    assert!(lore(&cmd1).status.success());
    let after = fs::read(&snap).expect("snapshot after");
    assert_eq!(before, after, "topology must not mutate the snapshot");

    let _ = fs::remove_dir_all(&dir);
}
