//! Receiver typing that turns method calls into proven `Calls` edges.
//! Each case names one call site and expects `decision: "edge"` in
//! `call_evidence`; the file is scanned with the real binary.

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn scan(name: &str, source: &str) -> serde_json::Value {
    let dir = std::env::temp_dir().join(format!("lore-rust-typing-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"t\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .unwrap();
    fs::write(dir.join("src/lib.rs"), source).unwrap();
    let out: PathBuf = dir.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .args(["scan", "--root"])
        .arg(&dir)
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stderr)
    );
    serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap()
}

fn decision(snap: &serde_json::Value, receiver: &str, callee: &str) -> String {
    snap["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["receiver"] == receiver && e["callee"] == callee)
        .map(|e| e["decision"].as_str().unwrap_or("").to_string())
        .unwrap_or_else(|| "no_evidence".to_string())
}

const SOURCE: &str = r#"
pub struct Lit;
impl Lit {
    pub fn hit(&self) -> bool { true }
}
pub struct Wrap(Lit);
pub enum Strat { Literal(Lit), Other(u8) }
impl Strat {
    pub fn by_variant(&self) -> bool {
        use self::Strat::*;
        match *self {
            Literal(ref s) => s.hit(),
            Other(_) => false,
        }
    }
}
impl Wrap {
    pub fn by_tuple_field(&self) -> bool { self.0.hit() }
}
pub fn make() -> Option<Lit> { Some(Lit) }
pub fn by_unwrap() -> bool {
    let l = make().unwrap();
    l.hit()
}
"#;

#[test]
fn enum_variant_patterns_tuple_fields_and_unwrap_type_the_receiver() {
    let snap = scan("typing", SOURCE);
    assert_eq!(
        decision(&snap, "s", "hit"),
        "edge",
        "match *self {{ Literal(ref s) }}"
    );
    assert_eq!(
        decision(&snap, "self.0", "hit"),
        "edge",
        "tuple struct field"
    );
    assert_eq!(
        decision(&snap, "l", "hit"),
        "edge",
        "let l = make().unwrap()"
    );
}
