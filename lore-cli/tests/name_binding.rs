//! Name-binding contract for Rust call and impl resolution.
//!
//! Each case is a small crate that compiles with rustc (verified when the
//! cases were written; `lore-audit/gen_repo_tests.py` regenerates this file
//! and re-checks them). A case states one fact about the call
//! `caller -> callee`:
//!
//! - `NoEdge`: no `Calls` edge may point into a `forbid` file (any edge at
//!   all when `forbid` is empty). The written name denotes something else:
//!   a local binding, a type variable, the prelude, or an external item.
//! - `Edge`: a `Calls` edge into `want` must exist. These guard against the
//!   binder refusing valid code.
//! - `Impls(n)`: the scan reports exactly `n` `Implements` edges.

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::Value;

#[derive(Debug, Clone, Copy)]
enum Expect {
    NoEdge,
    Edge,
    Impls(u64),
}

struct Case {
    id: &'static str,
    expect: Expect,
    caller: &'static str,
    callee: &'static str,
    want: &'static str,
    forbid: &'static [&'static str],
    construct: &'static str,
    files: &'static [(&'static str, &'static str)],
}

fn scan(case: &Case) -> Value {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir: PathBuf = std::env::temp_dir().join(format!(
        "lore_name_binding_{}_{}_{}",
        case.id.replace('-', "_"),
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    for (rel, text) in case.files {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().expect("file has a parent")).expect("create dirs");
        fs::write(&path, text).expect("write source");
    }
    fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("write manifest");
    let out = dir.join("scan.json");
    let status = Command::new(env!("CARGO_BIN_EXE_lore"))
        .current_dir(&dir)
        .args(["scan", "--root", ".", ".", "--out"])
        .arg(&out)
        .output()
        .expect("run lore scan");
    assert!(status.status.success(), "{}: lore scan failed", case.id);
    let value: Value =
        serde_json::from_str(&fs::read_to_string(&out).expect("read scan")).expect("parse scan");
    let _ = fs::remove_dir_all(&dir);
    value
}

fn edge_target_files(scan: &Value, case: &Case) -> Vec<String> {
    let units = scan["units"].as_array().expect("units");
    let callers: Vec<&str> = units
        .iter()
        .filter(|u| {
            u["name"].as_str() == Some(case.caller)
                && matches!(u["kind"].as_str(), Some("function" | "method"))
        })
        .filter_map(|u| u["id"].as_str())
        .collect();
    assert_eq!(callers.len(), 1, "{}: caller `{}`", case.id, case.caller);
    let file_of = |id: &str| {
        units
            .iter()
            .find(|u| u["id"].as_str() == Some(id))
            .and_then(|u| u["file_path"].as_str())
            .unwrap_or("?")
            .to_string()
    };
    let mut files: Vec<String> = scan["call_evidence"]
        .as_array()
        .expect("call_evidence")
        .iter()
        .filter(|e| {
            e["from"].as_str() == Some(callers[0])
                && e["callee"].as_str() == Some(case.callee)
                && e["decision"].as_str() == Some("edge")
        })
        .filter_map(|e| e["to"].as_str())
        .map(file_of)
        .collect();
    files.sort();
    files.dedup();
    files
}

fn check(case: &Case) -> Result<(), String> {
    let scan = scan(case);
    match case.expect {
        Expect::Impls(want) => {
            let got = scan["implements_edges"].as_u64().unwrap_or(u64::MAX);
            (got == want).then_some(()).ok_or_else(|| {
                format!(
                    "{}: implements_edges={got}, want {want} ({})",
                    case.id, case.construct
                )
            })
        }
        Expect::NoEdge => {
            let targets = edge_target_files(&scan, case);
            let wrong: Vec<&String> = targets
                .iter()
                .filter(|t| case.forbid.is_empty() || case.forbid.contains(&t.as_str()))
                .collect();
            wrong.is_empty().then_some(()).ok_or_else(|| {
                format!(
                    "{}: false edge into {wrong:?} ({})",
                    case.id, case.construct
                )
            })
        }
        Expect::Edge => {
            let targets = edge_target_files(&scan, case);
            let ok = targets.iter().any(|t| t == case.want)
                && !targets.iter().any(|t| case.forbid.contains(&t.as_str()));
            ok.then_some(()).ok_or_else(|| {
                format!(
                    "{}: want an edge into {}, got {targets:?} ({})",
                    case.id, case.want, case.construct
                )
            })
        }
    }
}

fn run(cases: &[&Case]) {
    let failures: Vec<String> = cases.iter().filter_map(|case| check(case).err()).collect();
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

const CASES: &[Case] = &[
    Case {
        id: "R4-N01",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "nested fn helper inside the body shadows a glob-imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse decoy::*;\npub fn caller() {\n    fn helper() {}\n    helper();\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N02",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "load",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "type alias Config = String in the caller module; decoy::Config has load()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub trait Load { fn load(&self); }\nimpl Load for String { fn load(&self) {} }\npub mod b {\n    use super::Load;\n    type Config = String;\n    pub fn caller(c: &Config) {\n        c.load();\n    }\n}\n"),
            ("src/decoy.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-N03",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "max",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "pub(in crate::decoy) fn max is not importable by a glob; std::cmp::max is the target",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse crate::decoy::*;\nuse std::cmp::*;\npub fn caller() -> i32 {\n    max(1, 2)\n}\n"),
            ("src/decoy.rs", "pub(in crate::decoy) fn max(a: i32, _b: i32) -> i32 { a }\npub fn other() -> i32 { max(1, 2) }\n"),
        ],
    },
    Case {
        id: "R4-N04",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "push",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "prelude Vec::new() receiver with an unimported local struct Vec that has push()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub fn caller() {\n    let mut v = Vec::new();\n    v.push(1u8);\n}\n"),
            ("src/decoy.rs", "pub struct Vec;\nimpl Vec { pub fn push(&self, _x: u8) {} }\n"),
        ],
    },
    Case {
        id: "R4-N05",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "exists",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "struct field typed with imported std PathBuf; unimported local struct PathBuf has exists()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse std::path::PathBuf;\npub struct Holder { pub p: PathBuf }\npub fn caller(h: &Holder) -> bool {\n    h.p.exists()\n}\n"),
            ("src/decoy.rs", "pub struct PathBuf;\nimpl PathBuf { pub fn exists(&self) -> bool { true } }\n"),
        ],
    },
    Case {
        id: "R4-N06",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "len",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "fn make() -> String (prelude) feeding let s = make(); unimported local struct String has len()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub fn make() -> String { String::new() }\npub fn caller() -> usize {\n    let s = make();\n    s.len()\n}\n"),
            ("src/decoy.rs", "pub struct String;\nimpl String { pub fn len(&self) -> usize { 0 } }\n"),
        ],
    },
    Case {
        id: "R4-N07",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "is_ok",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "let d = current_dir() binds std::env::current_dir; an unrelated local fn current_dir returns a local type",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse std::env::current_dir;\npub fn caller() -> bool {\n    let d = current_dir();\n    d.is_ok()\n}\n"),
            ("src/decoy.rs", "pub struct Thing;\nimpl Thing { pub fn is_ok(&self) -> bool { true } }\npub fn current_dir() -> Thing { Thing }\n"),
        ],
    },
    Case {
        id: "R4-N08",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "module-level const named helper shadows a glob-imported fn helper",
        files: &[
            ("src/lib.rs", "#![allow(non_upper_case_globals)]\npub mod decoy;\nuse decoy::*;\nfn noop() {}\nconst helper: fn() = noop;\npub fn caller() {\n    helper();\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N09",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "make",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "T::make() on a generic parameter T with an unimported local struct T that has make()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub trait Maker { fn make(); }\npub fn caller<T: Maker>() {\n    T::make();\n}\n"),
            ("src/decoy.rs", "pub struct T;\nimpl T { pub fn make() {} }\n"),
        ],
    },
    Case {
        id: "R4-N10",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "closure parameter named helper shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse decoy::helper;\nfn noop() {}\npub fn caller() {\n    let f = |helper: fn()| helper();\n    f(noop);\n    let _ = helper;\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N11",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "if let Some(helper) = opt shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse decoy::helper;\npub fn caller(opt: Option<fn()>) {\n    if let Some(helper) = opt {\n        helper();\n    }\n    let _ = helper;\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N12",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "for helper in fns shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse decoy::helper;\npub fn caller(fns: Vec<fn()>) {\n    for helper in fns {\n        helper();\n    }\n    let _ = helper;\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N13",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "parameter helper: impl Fn() shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\n#[allow(unused_imports)]\nuse decoy::helper;\npub fn caller(helper: impl Fn()) {\n    helper();\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N14",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "len",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "let c = decoy::Config; let c = String::new(); c.len() - the second let shadows the first",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub fn caller() -> usize {\n    let c = decoy::Config;\n    let _ = &c;\n    let c = String::new();\n    c.len()\n}\n"),
            ("src/decoy.rs", "pub struct Config;\nimpl Config { pub fn len(&self) -> usize { 0 } }\n"),
        ],
    },
    Case {
        id: "R4-N15",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "go",
        want: "",
        forbid: &["src/util.rs"],
        construct: "util::go() inside a module that declares its own inline mod util; crate::util::go is a decoy",
        files: &[
            ("src/lib.rs", "pub mod util;\npub mod inner;\n"),
            ("src/util.rs", "pub fn go() {}\n"),
            ("src/inner.rs", "mod util {\n    pub fn go() {}\n}\npub fn caller() {\n    util::go();\n}\n"),
        ],
    },
    Case {
        id: "R4-N16",
        expect: Expect::NoEdge,
        caller: "run",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "self.helper() inside impl S; an unrelated decoy::S also has helper()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub struct S;\nimpl S {\n    pub fn run(&self) {\n        self.helper();\n    }\n    fn helper(&self) {}\n}\n"),
            ("src/decoy.rs", "pub struct S;\nimpl S { pub fn helper(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-N17",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "match arm binding helper shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse decoy::helper;\npub fn caller(opt: Option<fn()>) {\n    match opt {\n        Some(helper) => helper(),\n        None => {}\n    }\n    let _ = helper;\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-N18",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "get",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "HashMap from std::collections with an unimported local struct HashMap that has get()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse std::collections::HashMap;\npub fn caller(m: &HashMap<u8, u8>) -> bool {\n    m.get(&1).is_some()\n}\n"),
            ("src/decoy.rs", "pub struct HashMap;\nimpl HashMap { pub fn get(&self, _k: &u8) -> Option<u8> { None } }\n"),
        ],
    },
    Case {
        id: "R4-N19",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "run",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "extern-crate-like path std::process::Command::new().status() vs local struct Command",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse std::process::Command;\npub fn caller() {\n    let mut c = Command::new(\"true\");\n    let _ = c.status();\n    run(&mut c);\n}\nfn run(_c: &mut Command) {}\n"),
            ("src/decoy.rs", "pub struct Command;\nimpl Command { pub fn status(&self) {} }\npub fn run() {}\n"),
        ],
    },
    Case {
        id: "R4-NI1",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "blanket impl<T> Marker for T with a local struct named T",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub trait Marker {}\nimpl<T> Marker for T {}\n"),
            ("src/decoy.rs", "pub struct T;\n"),
        ],
    },
    Case {
        id: "R4-NI2",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "impl Tr for std::string::String with a local struct String in the same module",
        files: &[
            ("src/lib.rs", "pub trait Tr {}\npub struct String;\nimpl Tr for std::string::String {}\n"),
        ],
    },
    Case {
        id: "R4-NI3",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "use std::fmt; impl fmt::Display for Foo with a local trait Display in the same module",
        files: &[
            ("src/lib.rs", "use std::fmt;\npub trait Display {}\npub struct Foo;\nimpl fmt::Display for Foo {\n    fn fmt(&self, _f: &mut fmt::Formatter<'_>) -> fmt::Result { Ok(()) }\n}\n"),
        ],
    },
    Case {
        id: "R4-NI4",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "impl Default for Foo (prelude trait) with a local trait Default in another module",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub struct Foo;\nimpl Default for Foo { fn default() -> Self { Foo } }\n"),
            ("src/decoy.rs", "pub trait Default {}\n"),
        ],
    },
    Case {
        id: "R4-P01",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "use crate::target::helper; helper()",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::helper;\npub fn caller() {\n    helper();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P02",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "use crate::target::*; helper()",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::*;\npub fn caller() {\n    helper();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P03",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "crate::target::helper()",
        files: &[
            ("src/lib.rs", "pub mod target;\npub fn caller() {\n    crate::target::helper();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P04",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/target.rs",
        forbid: &[],
        construct: "parameter c: &Config with use crate::target::Config; c.load()",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::Config;\npub fn caller(c: &Config) {\n    c.load();\n}\n"),
            ("src/target.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-P05",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/target.rs",
        forbid: &[],
        construct: "let c = Config::new(); c.load()",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::Config;\npub fn caller() {\n    let c = Config::new();\n    c.load();\n}\n"),
            ("src/target.rs", "pub struct Config;\nimpl Config {\n    pub fn new() -> Self { Config }\n    pub fn load(&self) {}\n}\n"),
        ],
    },
    Case {
        id: "R4-P06",
        expect: Expect::Edge,
        caller: "run",
        callee: "assoc",
        want: "src/lib.rs",
        forbid: &[],
        construct: "Self::assoc() inside an impl",
        files: &[
            ("src/lib.rs", "pub struct S;\nimpl S {\n    pub fn run(&self) {\n        Self::assoc();\n    }\n    fn assoc() {}\n}\n"),
        ],
    },
    Case {
        id: "R4-P07",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/lib.rs",
        forbid: &[],
        construct: "child module: use super::*; helper() where the parent fn is private",
        files: &[
            ("src/lib.rs", "fn helper() {}\npub mod child {\n    use super::*;\n    pub fn caller() {\n        helper();\n    }\n}\n"),
        ],
    },
    Case {
        id: "R4-P08",
        expect: Expect::Edge,
        caller: "caller",
        callee: "go",
        want: "src/lib.rs",
        forbid: &[],
        construct: "parameter typed with a path: s: &a::S; s.go()",
        files: &[
            ("src/lib.rs", "pub mod a {\n    pub struct S;\n    impl S { pub fn go(&self) {} }\n}\npub fn caller(s: &a::S) {\n    s.go();\n}\n"),
        ],
    },
    Case {
        id: "R4-P09",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "pub use re-export: crate::api::helper()",
        files: &[
            ("src/lib.rs", "pub mod target;\npub mod api {\n    pub use crate::target::helper;\n}\npub fn caller() {\n    crate::api::helper();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P10",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/target.rs",
        forbid: &[],
        construct: "field chain h.c.load() with struct Holder { c: Config }",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::Config;\npub struct Holder { pub c: Config }\npub fn caller(h: &Holder) {\n    h.c.load();\n}\n"),
            ("src/target.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-P11",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/target.rs",
        forbid: &[],
        construct: "let c = make(); c.load() where make() -> Config is a workspace fn",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::{make, Config};\npub fn caller() {\n    let c = make();\n    c.load();\n    let _: Option<Config> = None;\n}\n"),
            ("src/target.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\npub fn make() -> Config { Config }\n"),
        ],
    },
    Case {
        id: "R4-P12",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/target.rs",
        forbid: &[],
        construct: "trait impl method on a concrete receiver",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::{Config, Loader};\npub fn caller(c: &Config) {\n    c.load();\n}\n"),
            ("src/target.rs", "pub trait Loader { fn load(&self); }\npub struct Config;\nimpl Loader for Config { fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-P13",
        expect: Expect::Edge,
        caller: "caller",
        callee: "h",
        want: "src/target.rs",
        forbid: &[],
        construct: "use crate::target::helper as h; h()",
        files: &[
            ("src/lib.rs", "pub mod target;\nuse crate::target::helper as h;\npub fn caller() {\n    h();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P14",
        expect: Expect::Edge,
        caller: "caller",
        callee: "max",
        want: "src/target.rs",
        forbid: &[],
        construct: "glob import of a pub(super) fn from a sibling module",
        files: &[
            ("src/lib.rs", "pub mod target;\npub mod user {\n    use crate::target::*;\n    pub fn caller() -> i32 {\n        max(1, 2)\n    }\n}\n"),
            ("src/target.rs", "pub(super) fn max(a: i32, _b: i32) -> i32 { a }\n"),
        ],
    },
    Case {
        id: "R4-P15",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/a.rs",
        forbid: &["src/b.rs"],
        construct: "two types named Config in two modules; the caller imports crate::a::Config",
        files: &[
            ("src/lib.rs", "pub mod a;\npub mod b;\nuse crate::a::Config;\npub fn caller(c: &Config) {\n    c.load();\n}\n"),
            ("src/a.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
            ("src/b.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R4-P16",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "use crate::target::{self}; target::helper() from another module",
        files: &[
            ("src/lib.rs", "pub mod target;\npub mod user {\n    use crate::target::{self};\n    pub fn caller() {\n        target::helper();\n    }\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P17",
        expect: Expect::Edge,
        caller: "caller",
        callee: "go",
        want: "src/util.rs",
        forbid: &[],
        construct: "super::util::go() from a sibling module",
        files: &[
            ("src/lib.rs", "pub mod util;\npub mod inner;\n"),
            ("src/util.rs", "pub fn go() {}\n"),
            ("src/inner.rs", "pub fn caller() {\n    super::util::go();\n}\n"),
        ],
    },
    Case {
        id: "R4-P18",
        expect: Expect::Edge,
        caller: "caller",
        callee: "helper",
        want: "src/target.rs",
        forbid: &[],
        construct: "block-level use crate::target::helper inside the function body",
        files: &[
            ("src/lib.rs", "pub mod target;\npub fn caller() {\n    use crate::target::helper;\n    helper();\n}\n"),
            ("src/target.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R4-P19",
        expect: Expect::Edge,
        caller: "caller",
        callee: "load",
        want: "src/lib.rs",
        forbid: &[],
        construct: "generic wrapper: w: &Wrap<Config>; w.inner.load()",
        files: &[
            ("src/lib.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\npub struct Wrap<T> { pub inner: T }\npub fn caller(w: &Wrap<Config>) {\n    w.inner.load();\n}\n"),
        ],
    },
    Case {
        id: "R4-PI1",
        expect: Expect::Impls(1),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "impl Loader for Config, both declared in the crate",
        files: &[
            ("src/lib.rs", "pub trait Loader {}\npub struct Config;\nimpl Loader for Config {}\n"),
        ],
    },
    Case {
        id: "R4-PI2",
        expect: Expect::Impls(1),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "impl crate::traits::Loader for target::Config across modules",
        files: &[
            ("src/lib.rs", "pub mod traits { pub trait Loader {} }\npub mod target { pub struct Config; }\nimpl crate::traits::Loader for target::Config {}\n"),
        ],
    },
    Case {
        id: "R3-FE-1",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "max",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "a private fn max is not importable by a glob; std::cmp::max is the target",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse crate::decoy::*;\nuse std::cmp::*;\npub fn caller() -> i32 {\n    max(1, 2)\n}\n"),
            ("src/decoy.rs", "fn max(a: i32, _b: i32) -> i32 { a }\npub fn other() -> i32 { max(1, 2) }\n"),
        ],
    },
    Case {
        id: "R3-FE-2",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "exists",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "p: &std::path::Path with one unimported local struct Path that has exists()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub fn caller(p: &std::path::Path) -> bool {\n    p.exists()\n}\n"),
            ("src/decoy.rs", "pub struct Path;\nimpl Path { pub fn exists(&self) -> bool { true } }\n"),
        ],
    },
    Case {
        id: "R3-FE-3",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "load",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "generic parameter named Config with a local struct Config that has load()",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub trait Loader { fn load(&self); }\npub fn caller<Config: Loader>(c: &Config) {\n    c.load();\n}\n"),
            ("src/decoy.rs", "pub struct Config;\nimpl Config { pub fn load(&self) {} }\n"),
        ],
    },
    Case {
        id: "R3-FE-7",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "helper",
        want: "",
        forbid: &["src/decoy.rs"],
        construct: "let helper = || {} shadows an imported fn helper",
        files: &[
            ("src/lib.rs", "pub mod decoy;\n#[allow(unused_imports)]\nuse decoy::helper;\npub fn caller() {\n    let helper = || {};\n    helper();\n}\n"),
            ("src/decoy.rs", "pub fn helper() {}\n"),
        ],
    },
    Case {
        id: "R-FE-10",
        expect: Expect::NoEdge,
        caller: "caller",
        callee: "describe",
        want: "",
        forbid: &["src/a.rs"],
        construct: "two inline-module types named Config in one file; the receiver is b::Config",
        files: &[
            ("src/lib.rs", "pub mod a;\npub trait Describe { fn describe(&self) {} }\npub mod b {\n    pub struct Config;\n    impl super::Describe for Config {}\n}\npub fn caller(c: &b::Config) {\n    use Describe as _;\n    c.describe();\n}\n"),
            ("src/a.rs", "pub struct Config;\nimpl Config { pub fn describe(&self) {} }\n"),
        ],
    },
    Case {
        id: "R3-FI-1",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "impl Loader for String (prelude) with a local struct String in another module",
        files: &[
            ("src/lib.rs", "pub mod decoy;\npub trait Loader {}\nimpl Loader for String {}\n"),
            ("src/decoy.rs", "pub struct String;\n"),
        ],
    },
    Case {
        id: "R3-FI-2",
        expect: Expect::Impls(0),
        caller: "",
        callee: "",
        want: "",
        forbid: &[],
        construct: "use std::fmt::*; impl Display for Foo with a local trait Display in another module",
        files: &[
            ("src/lib.rs", "pub mod decoy;\nuse std::fmt::*;\npub struct Foo;\nimpl Display for Foo {\n    fn fmt(&self, _f: &mut Formatter<'_>) -> Result { Ok(()) }\n}\n"),
            ("src/decoy.rs", "pub trait Display {}\n"),
        ],
    },
];

#[test]
fn a_name_bound_elsewhere_never_becomes_a_call_edge() {
    let cases: Vec<&Case> = CASES
        .iter()
        .filter(|c| matches!(c.expect, Expect::NoEdge))
        .collect();
    assert!(cases.len() >= 20);
    run(&cases);
}

#[test]
fn valid_bindings_still_resolve() {
    let cases: Vec<&Case> = CASES
        .iter()
        .filter(|c| matches!(c.expect, Expect::Edge))
        .collect();
    assert!(cases.len() >= 15);
    run(&cases);
}

#[test]
fn impl_headers_bind_both_names_in_their_own_module() {
    let cases: Vec<&Case> = CASES
        .iter()
        .filter(|c| matches!(c.expect, Expect::Impls(_)))
        .collect();
    assert!(cases.len() >= 6);
    run(&cases);
}
