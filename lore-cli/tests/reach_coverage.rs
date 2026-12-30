//! Capability rules must not be bypassed by code that reaches a library
//! without a direct, provable call.
//!
//! Each case is a small project with one `capability_rules.forbid` entry.
//! `Caught(f)` requires `lore check` to report function `f`; `Clean(f)`
//! requires that it does not. The clean cases guard against flagging code
//! that only looks similar (a shadowing local, a string, an unrelated trait).

use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

enum Expect {
    Caught(&'static str),
    Clean(&'static str),
}
use Expect::{Caught, Clean};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn project(name: &str, files: &[(&str, &str)]) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "lore_reach_{name}_{}_{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::SeqCst)
    ));
    let _ = fs::remove_dir_all(&dir);
    for (path, text) in files {
        let full = dir.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, text).unwrap();
    }
    dir
}

fn check(dir: &PathBuf, extra: &[&str]) -> (bool, String) {
    // `LORE_REACH_BIN` runs the same cases against another build, to show
    // which of them an older binary misses.
    let binary =
        std::env::var("LORE_REACH_BIN").unwrap_or_else(|_| env!("CARGO_BIN_EXE_lore").to_string());
    let out = Command::new(binary)
        .arg("check")
        .args(extra)
        .arg(dir)
        .output()
        .expect("run lore check");
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn assert_expectations(name: &str, files: &[(&str, &str)], expectations: &[Expect]) {
    let dir = project(name, files);
    let (_, text) = check(&dir, &[]);
    for expectation in expectations {
        let (function, want) = match expectation {
            Caught(f) => (f, true),
            Clean(f) => (f, false),
        };
        let needle = format!("::{function} -> ");
        let reported = text
            .lines()
            .any(|l| l.starts_with("FAIL capability_forbid") && l.contains(&needle));
        assert_eq!(
            reported, want,
            "{name}: `{function}` reported={reported}, expected {want}\n{text}"
        );
    }
    let _ = fs::remove_dir_all(&dir);
}

const CARGO: &str = "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";
const RUST_RULE: &str = "[capability_rules]\nforbid = [[\"src\", \"std::fs\"]]\n";

#[test]
fn rust_references_and_macro_arguments_reach_the_library() {
    assert_expectations(
        "rust_refs",
        &[
            ("Cargo.toml", CARGO),
            ("lore.toml", RUST_RULE),
            (
                "src/lib.rs",
                r#"
fn danger() -> bool {
    std::fs::remove_file("x").is_ok()
}
fn run(f: fn() -> bool) -> bool {
    f()
}
pub fn in_macro() {
    println!("{:?}", std::fs::read("x"));
}
pub fn internal_in_macro() {
    println!("{}", danger());
}
pub fn fn_pointer() {
    let f = std::fs::remove_file;
    let _ = f("x");
}
pub fn internal_fn_pointer() -> bool {
    let f = danger;
    f()
}
pub fn passed_as_argument() -> bool {
    run(danger)
}
pub fn clean_shadowed_reference() -> i32 {
    let danger = 1;
    danger
}
pub struct Store;
impl Store {
    pub fn wipe(&self) -> bool {
        std::fs::remove_file("x").is_ok()
    }
}
pub fn method_in_macro(s: &Store) {
    assert!(s.wipe());
}
pub fn clean_text_in_macro() {
    println!("std::fs::remove_file(x) and danger()");
}
pub fn clean_unrelated() -> i32 {
    1 + 1
}
"#,
            ),
        ],
        &[
            Caught("in_macro"),
            Caught("internal_in_macro"),
            Caught("fn_pointer"),
            Caught("internal_fn_pointer"),
            Caught("passed_as_argument"),
            Caught("method_in_macro"),
            Clean("clean_shadowed_reference"),
            Clean("clean_text_in_macro"),
            Clean("clean_unrelated"),
        ],
    );
}

#[test]
fn rust_trait_dispatch_reaches_every_workspace_implementation() {
    assert_expectations(
        "rust_dispatch",
        &[
            ("Cargo.toml", CARGO),
            ("lore.toml", RUST_RULE),
            (
                "src/lib.rs",
                r#"
pub trait Store {
    fn save(&self);
    fn twice(&self) {
        self.save();
    }
}
pub struct Disk;
impl Store for Disk {
    fn save(&self) {
        let _ = std::fs::write("x", "y");
    }
}
pub struct Mem;
impl Store for Mem {
    fn save(&self) {}
}
pub trait Other {
    fn save(&self);
}
impl Other for Mem {
    fn save(&self) {}
}
pub fn via_dyn(s: &dyn Store) {
    s.save()
}
pub fn via_box(s: Box<dyn Store>) {
    s.save()
}
pub fn via_impl_trait(s: &impl Store) {
    s.save()
}
pub fn via_generic<S: Store>(s: &S) {
    s.save()
}
pub fn via_where<S>(s: S)
where
    S: Store,
{
    s.save()
}
pub fn via_default_method(s: &dyn Store) {
    s.twice()
}
pub fn clean_other_trait(o: &dyn Other) {
    o.save()
}
pub fn clean_concrete(m: &Mem) {
    Store::save(m)
}
"#,
            ),
        ],
        &[
            Caught("via_dyn"),
            Caught("via_box"),
            Caught("via_impl_trait"),
            Caught("via_generic"),
            Caught("via_where"),
            Caught("via_default_method"),
            Clean("clean_other_trait"),
        ],
    );
}

const GO_RULE: &str = "[capability_rules]\nforbid = [[\"main.go\", \"os\"]]\n";

#[test]
fn go_interfaces_func_values_and_scheduled_calls_reach_the_library() {
    assert_expectations(
        "go_reach",
        &[
            ("go.mod", "module example.com/m\n\ngo 1.21\n"),
            ("lore.toml", GO_RULE),
            (
                "main.go",
                r#"package main

import "os"

type Store interface{ Save() }
type Wide interface {
	Save()
	Load()
}
type Disk struct{}

func (Disk) Save() { os.WriteFile("x", nil, 0o644) }

type Mem struct{}

func (Mem) Save() {}

func danger()                { os.Remove("x") }
func viaIface(s Store)       { s.Save() }
func viaFuncValue()          { f := os.Remove; f("x") }
func viaInternalValue()      { f := danger; f() }
func viaGo()                 { go danger() }
func viaDefer()              { defer danger() }
func viaGoExternal()         { go os.Remove("x") }
func cleanWideIface(w Wide)  { w.Save() }
func cleanConcrete(m Mem)    { m.Save() }
func cleanShadow()           { danger := 1; _ = danger }
func main()                  {}
"#,
            ),
        ],
        &[
            Caught("viaIface"),
            Caught("viaFuncValue"),
            Caught("viaInternalValue"),
            Caught("viaGo"),
            Caught("viaDefer"),
            Caught("viaGoExternal"),
            Clean("cleanWideIface"),
            Clean("cleanConcrete"),
            Clean("cleanShadow"),
        ],
    );
}

#[test]
fn go_dot_import_calls_are_attributed_to_the_imported_package() {
    assert_expectations(
        "go_dot",
        &[
            ("go.mod", "module example.com/m\n\ngo 1.21\n"),
            ("lore.toml", GO_RULE),
            (
                "main.go",
                r#"package main

import . "os"

func Local() {}

func viaDot()     { Remove("x") }
func cleanLocal() { Local() }
func cleanLower() { helper() }
func helper()     {}
func main()       {}
"#,
            ),
        ],
        &[Caught("viaDot"), Clean("cleanLocal"), Clean("cleanLower")],
    );
}

#[test]
fn strict_fails_when_a_file_was_not_analysed() {
    let dir = project(
        "strict",
        &[
            ("go.mod", "module example.com/m\n\ngo 1.21\n"),
            ("lore.toml", GO_RULE),
            ("main.go", "package main\n\nfunc main() {}\n"),
            (
                "win.go",
                "//go:build windows\n\npackage main\n\nimport \"os\"\n\nfunc wipe() { os.Remove(\"x\") }\n",
            ),
        ],
    );
    let (ok, text) = check(&dir, &[]);
    assert!(
        ok,
        "without --strict a skipped file is only reported:\n{text}"
    );
    let (ok, text) = check(&dir, &["--strict"]);
    assert!(!ok, "--strict must fail on a skipped file:\n{text}");
    assert!(text.contains("FAIL strict_coverage"), "{text}");
    let _ = fs::remove_dir_all(&dir);
}
