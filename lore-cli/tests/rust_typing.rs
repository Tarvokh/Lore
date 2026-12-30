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

const MACROS: &str = r#"
pub struct Store;
impl Store {
    pub fn wipe(&self) -> bool { true }
    pub fn name(&self) -> String { String::new() }
}
pub fn checked() -> Store { Store }
pub fn in_assert(s: &Store) {
    assert!(s.wipe(), "failed: {}", s.name());
}
pub fn nested() -> String {
    format!("{}", format!("{}", checked().name()))
}
"#;

const SHADOWED: &str = r#"
macro_rules! assert {
    ($e:expr) => { stringify!($e) };
}
pub struct Store;
impl Store {
    pub fn wipe(&self) -> bool { true }
}
pub fn in_shadowed(s: &Store) {
    assert!(s.wipe());
}
"#;

#[test]
fn calls_in_std_macro_arguments_are_proven() {
    let snap = scan("macros", MACROS);
    assert_eq!(decision(&snap, "s", "wipe"), "edge", "assert!(s.wipe())");
    assert_eq!(
        decision(&snap, "s", "name"),
        "edge",
        "format argument of assert!"
    );
    let checked = snap["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["callee"] == "checked" && e["decision"] == "edge");
    assert!(checked, "checked() inside nested format!");
}

#[test]
fn a_workspace_macro_rules_with_a_std_name_hides_its_arguments() {
    let snap = scan("shadowed", SHADOWED);
    assert_eq!(decision(&snap, "s", "wipe"), "no_evidence");
}

const CHAINS: &str = r#"
pub struct Glob;
pub struct Matcher;
pub struct Error;
impl Glob {
    pub fn new(_p: &str) -> Result<Glob, Error> { Ok(Glob) }
    pub fn compile(&self) -> Matcher { Matcher }
}
impl Matcher {
    pub fn is_match(&self) -> bool { true }
}
pub fn find() -> Option<Glob> { None }
pub fn chain() -> bool {
    Glob::new("x").unwrap().compile().is_match()
}
pub fn chain_expect() -> bool {
    find().expect("glob").compile().is_match()
}
pub fn chain_try() -> Result<bool, Error> {
    Ok(Glob::new("x")?.compile().is_match())
}
pub fn in_debug_assert(m: &Matcher) {
    debug_assert!(m.is_match());
}
"#;

#[test]
fn unwrap_expect_and_try_chains_type_the_receiver() {
    let snap = scan("chains", CHAINS);
    for receiver in [
        "Glob::new(\"x\").unwrap()",
        "find().expect(\"glob\")",
        "Glob::new(\"x\")?",
    ] {
        assert_eq!(decision(&snap, receiver, "compile"), "edge", "{receiver}");
    }
    assert_eq!(
        decision(&snap, "Glob::new(\"x\")?.compile()", "is_match"),
        "edge",
        "segment after a ? step"
    );
    assert_eq!(
        decision(&snap, "m", "is_match"),
        "no_evidence",
        "debug_assert! arguments are not run in release builds"
    );
}

const LOOPS: &str = r#"
pub struct Strat;
impl Strat {
    pub fn hit(&self) -> bool { true }
}
pub struct Set { strats: Vec<Strat>, fixed: [Strat; 2] }
impl Set {
    pub fn by_ref(&self) -> bool {
        for s in &self.strats {
            if s.hit() { return true; }
        }
        false
    }
    pub fn by_iter(&self) -> bool {
        for t in self.fixed.iter() {
            if t.hit() { return true; }
        }
        false
    }
}
"#;

#[test]
fn for_loops_over_vec_and_array_fields_type_the_item() {
    let snap = scan("loops", LOOPS);
    assert_eq!(decision(&snap, "s", "hit"), "edge", "for s in &self.strats");
    assert_eq!(
        decision(&snap, "t", "hit"),
        "edge",
        "for t in self.fixed.iter()"
    );
}

const GO_CLOSURE: &str = r#"package main

type Router interface{ Get(p string) }
type Mux struct{}

func (m *Mux) Get(p string)                {}
func (m *Mux) Route(p string, f func(r Router)) { f(m) }
func NewRouter() *Mux                       { return &Mux{} }

func main() {
	r := NewRouter()
	r.Get("/outer")
	r.Route("/", func(r Router) {
		r.Get("/inner")
	})
}
"#;

#[test]
fn go_closure_parameter_hides_the_outer_local() {
    let dir = std::env::temp_dir().join(format!("lore-go-closure-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    fs::write(dir.join("main.go"), GO_CLOSURE).unwrap();
    let out = dir.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .args(["scan", "--root"])
        .arg(&dir)
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(status.status.success());
    let snap: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let gets: Vec<&serde_json::Value> = snap["call_evidence"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["callee"] == "Get" && e["receiver"] == "r")
        .collect();
    let edges = gets.iter().filter(|e| e["decision"] == "edge").count();
    assert_eq!(gets.len(), 2, "both r.Get calls are recorded");
    assert_eq!(
        edges, 1,
        "only the outer r.Get (r is *Mux) is a proven call: {gets:?}"
    );
}

const GO_RECEIVER_LIBS: &str = r#"package main

import (
	"bytes"
	"testing"
)

func render() string {
	buf := new(bytes.Buffer)
	return buf.String()
}

func check(t *testing.T) {
	t.Errorf("x")
}
"#;

#[test]
fn go_methods_on_library_typed_receivers_reach_the_library() {
    let dir = std::env::temp_dir().join(format!("lore-go-recv-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    fs::write(dir.join("main.go"), GO_RECEIVER_LIBS).unwrap();
    let out = dir.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .args(["scan", "--root"])
        .arg(&dir)
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(status.status.success());
    let snap: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let libs: Vec<&str> = snap["external_calls"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["library"].as_str())
        .collect();
    assert!(
        libs.contains(&"bytes"),
        "buf := new(bytes.Buffer); buf.String(): {libs:?}"
    );
    assert!(
        libs.contains(&"testing"),
        "t *testing.T; t.Errorf(): {libs:?}"
    );
}

/// `lore check` capability verdicts: proven path -> FAIL, no path but a call
/// with an unknown target -> UNPROVEN (exit 0, `--strict` exit 1), else ok.
#[test]
fn capability_rule_with_unknown_call_target_is_unproven() {
    let dir = std::env::temp_dir().join(format!("lore-unproven-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("pure")).unwrap();
    fs::create_dir_all(dir.join("clean")).unwrap();
    fs::write(dir.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    fs::write(
        dir.join("pure/pure.go"),
        "package pure\n\nfunc Apply(f func() string) string {\n\treturn f()\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("clean/clean.go"),
        "package clean\n\nfunc Add(a, b int) int {\n\treturn a + b\n}\n",
    )
    .unwrap();
    let config = dir.join("lore.toml");
    fs::write(
        &config,
        "[capability_rules]\nforbid = [[\"pure\", \"os\"], [\"clean\", \"os\"]]\n",
    )
    .unwrap();
    let run = |strict: bool| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_lore"));
        cmd.arg("check").arg(&dir).arg("--config").arg(&config);
        if strict {
            cmd.arg("--strict");
        }
        cmd.output().unwrap()
    };
    let out = run(false);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert_eq!(out.status.code(), Some(0), "{text}");
    assert!(text.contains("UNPROVEN capability pure -> os"), "{text}");
    assert!(
        !text.contains("clean -> os"),
        "clean has no unknown call: {text}"
    );
    assert!(text.contains("result: unproven"), "{text}");
    assert_eq!(run(true).status.code(), Some(1));
}

/// A library type written through an alias in one file (`flag` for pflag)
/// names its library from every file and package that reaches it: through a
/// method return (`cmd.Flags().HasFlags()`) and from another package
/// (`cmd *m.Command`, `flags := cmd.Flags()`).
#[test]
fn go_library_types_keep_their_library_across_files_and_packages() {
    let dir = std::env::temp_dir().join(format!("lore-go-alias-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("doc")).unwrap();
    fs::write(dir.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    fs::write(
        dir.join("a.go"),
        "package m\n\nimport flag \"github.com/spf13/pflag\"\n\ntype Command struct{ fs *flag.FlagSet }\n\nfunc (c *Command) Flags() *flag.FlagSet { return c.fs }\n",
    )
    .unwrap();
    fs::write(
        dir.join("b.go"),
        "package m\n\nfunc Other(cmd *Command) bool {\n\treturn cmd.Flags().HasFlags()\n}\n",
    )
    .unwrap();
    fs::write(
        dir.join("doc/d.go"),
        "package doc\n\nimport \"example.com/m\"\n\nfunc Gen(cmd *m.Command) bool {\n\tflags := cmd.Flags()\n\treturn flags.HasFlags()\n}\n",
    )
    .unwrap();
    let out = dir.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .args(["scan", "--root"])
        .arg(&dir)
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(status.status.success());
    let snap: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let names: std::collections::HashMap<&str, &str> = snap["units"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| (u["id"].as_str().unwrap(), u["name"].as_str().unwrap()))
        .collect();
    let libs_of = |unit: &str| -> Vec<String> {
        snap["external_calls"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| names.get(e["from"].as_str().unwrap()) == Some(&unit))
            .map(|e| e["library"].as_str().unwrap().to_string())
            .collect()
    };
    assert_eq!(libs_of("Other"), vec!["github.com/spf13/pflag"]);
    assert_eq!(libs_of("Gen"), vec!["github.com/spf13/pflag"]);
}

/// With a Go toolchain, result types written in the standard library's
/// source type library values: `ts := httptest.NewServer(..)` then
/// `ts.Close()` reaches `net/http/httptest`, not an unknown target.
#[test]
fn go_standard_library_results_type_their_values() {
    let has_go = Command::new("go")
        .args(["env", "GOROOT"])
        .output()
        .is_ok_and(|o| o.status.success());
    if !has_go && std::env::var_os("GOROOT").is_none() {
        eprintln!("skip: no Go toolchain");
        return;
    }
    let dir = std::env::temp_dir().join(format!("lore-go-std-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("go.mod"), "module example.com/m\n\ngo 1.21\n").unwrap();
    fs::write(
        dir.join("main.go"),
        "package main\n\nimport \"net/http/httptest\"\n\nfunc Serve() {\n\tts := httptest.NewServer(nil)\n\tts.Close()\n}\n",
    )
    .unwrap();
    let out = dir.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .args(["scan", "--root"])
        .arg(&dir)
        .arg(&dir)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(status.status.success());
    let snap: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let calls: Vec<(String, String)> = snap["external_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["library"].as_str().unwrap().to_string(),
                e["symbol"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(
        calls.contains(&("net/http/httptest".to_string(), "Server.Close".to_string())),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|(lib, _)| lib == "?"), "{calls:?}");
}

/// A required module's source in the module cache types its values: with
/// `require example.org/lib v1.2.0`, `t := lib.New()` then `t.Close()`
/// reaches `example.org/lib`. The module is read at the written version.
#[test]
fn go_module_cache_results_type_their_values() {
    let dir = std::env::temp_dir().join(format!("lore-go-modcache-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let cache = dir.join("modcache");
    let work = dir.join("work");
    fs::create_dir_all(cache.join("example.org/lib@v1.2.0")).unwrap();
    fs::create_dir_all(&work).unwrap();
    fs::write(
        cache.join("example.org/lib@v1.2.0/lib.go"),
        "package lib\n\ntype Thing struct{}\n\nfunc New() *Thing { return &Thing{} }\n\nfunc (t *Thing) Close() {}\n",
    )
    .unwrap();
    fs::write(
        work.join("go.mod"),
        "module example.com/m\n\ngo 1.21\n\nrequire example.org/lib v1.2.0\n",
    )
    .unwrap();
    fs::write(
        work.join("main.go"),
        "package main\n\nimport \"example.org/lib\"\n\nfunc Run() {\n\tt := lib.New()\n\tt.Close()\n}\n",
    )
    .unwrap();
    let out = work.join("snap.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .env("GOMODCACHE", &cache)
        .env("XDG_CACHE_HOME", dir.join("xdg"))
        .args(["scan", "--root"])
        .arg(&work)
        .arg(&work)
        .arg("--out")
        .arg(&out)
        .output()
        .unwrap();
    assert!(status.status.success());
    let snap: serde_json::Value = serde_json::from_str(&fs::read_to_string(out).unwrap()).unwrap();
    let calls: Vec<(String, String)> = snap["external_calls"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| {
            (
                e["library"].as_str().unwrap().to_string(),
                e["symbol"].as_str().unwrap().to_string(),
            )
        })
        .collect();
    assert!(
        calls.contains(&("example.org/lib".to_string(), "Thing.Close".to_string())),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|(lib, _)| lib == "?"), "{calls:?}");
}
