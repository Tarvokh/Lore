//! The package DAG is checked at its real source: Cargo's own view of the
//! workspace manifests.
//!
//! `lore rules` can only see edges that happen to be in a scan JSON. This test
//! asks `cargo metadata --offline --locked --no-deps` for the workspace
//! packages and their declared dependencies, then verifies the layer edges and
//! that the graph is acyclic. `--no-deps` is deliberate: it needs no registry
//! download and works in a fully offline checkout.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mark {
    Visiting,
    Done,
}

/// Return one cycle as a list of package IDs, or `None` when `edges` is a DAG.
fn find_cycle(edges: &BTreeMap<String, Vec<String>>) -> Option<Vec<String>> {
    fn visit(
        node: &str,
        edges: &BTreeMap<String, Vec<String>>,
        marks: &mut BTreeMap<String, Mark>,
        stack: &mut Vec<String>,
    ) -> Option<Vec<String>> {
        match marks.get(node) {
            Some(Mark::Done) => return None,
            Some(Mark::Visiting) => {
                let start = stack.iter().position(|n| n == node).unwrap_or(0);
                let mut cycle = stack[start..].to_vec();
                cycle.push(node.to_string());
                return Some(cycle);
            }
            None => {}
        }
        marks.insert(node.to_string(), Mark::Visiting);
        stack.push(node.to_string());
        if let Some(next) = edges.get(node) {
            for target in next {
                if let Some(cycle) = visit(target, edges, marks, stack) {
                    return Some(cycle);
                }
            }
        }
        stack.pop();
        marks.insert(node.to_string(), Mark::Done);
        None
    }

    let mut marks = BTreeMap::new();
    let mut stack = Vec::new();
    for node in edges.keys() {
        if let Some(cycle) = visit(node, edges, &mut marks, &mut stack) {
            return Some(cycle);
        }
    }
    None
}

fn metadata() -> Value {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("Cargo.toml");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo"));
    let output = Command::new(cargo)
        .arg("metadata")
        .arg("--format-version")
        .arg("1")
        .arg("--offline")
        .arg("--locked")
        .arg("--no-deps")
        .arg("--manifest-path")
        .arg(&manifest)
        .output()
        .expect("run cargo metadata for the workspace");
    assert!(
        output.status.success(),
        "cargo metadata failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("parse cargo metadata JSON")
}

/// Edges between workspace members only. Dev-dependencies are excluded: Cargo
/// permits dev-dep cycles, and they are not architectural package edges.
fn workspace_edges(metadata: &Value) -> (BTreeMap<String, Vec<String>>, BTreeMap<String, String>) {
    let members: BTreeSet<String> = metadata["workspace_members"]
        .as_array()
        .expect("workspace_members array")
        .iter()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect();

    let mut name_to_id = BTreeMap::new();
    for package in metadata["packages"].as_array().expect("packages array") {
        let id = package["id"].as_str().expect("package id").to_string();
        if members.contains(&id) {
            let name = package["name"].as_str().expect("package name").to_string();
            name_to_id.insert(name, id);
        }
    }

    let mut edges: BTreeMap<String, Vec<String>> = name_to_id
        .values()
        .map(|id| (id.clone(), Vec::new()))
        .collect();
    for package in metadata["packages"].as_array().expect("packages array") {
        let id = package["id"].as_str().expect("package id").to_string();
        if !members.contains(&id) {
            continue;
        }
        let deps = package["dependencies"]
            .as_array()
            .expect("dependencies array");
        let targets: Vec<String> = deps
            .iter()
            .filter(|dep| dep["kind"].as_str().unwrap_or("normal") != "dev")
            .filter_map(|dep| {
                // `package` carries the real crate name when a dependency is
                // renamed in Cargo.toml.
                let name = dep["package"]
                    .as_str()
                    .or_else(|| dep["name"].as_str())
                    .unwrap_or("");
                name_to_id.get(name)
            })
            .cloned()
            .collect();
        let slot = edges.get_mut(&id).expect("workspace member node");
        *slot = targets;
    }
    for targets in edges.values_mut() {
        targets.sort();
        targets.dedup();
    }
    (edges, name_to_id)
}

#[test]
fn cycle_detector_catches_a_triangle() {
    let mut edges = BTreeMap::new();
    edges.insert("a".to_string(), vec!["b".to_string()]);
    edges.insert("b".to_string(), vec!["c".to_string()]);
    edges.insert("c".to_string(), vec!["a".to_string()]);
    let cycle = find_cycle(&edges).expect("triangle must be reported");
    assert_eq!(cycle.first().map(String::as_str), Some("a"));
    assert_eq!(cycle.last(), cycle.first());

    let mut dag = BTreeMap::new();
    dag.insert("a".to_string(), vec!["b".to_string()]);
    dag.insert("b".to_string(), Vec::new());
    assert!(find_cycle(&dag).is_none());
}

#[test]
fn workspace_package_dependencies_are_acyclic() {
    let metadata = metadata();
    let (edges, names) = workspace_edges(&metadata);

    for expected in ["lore-ir", "lore-parser", "lore-git", "lore-cli"] {
        assert!(
            names.contains_key(expected),
            "workspace is missing package {expected}"
        );
    }

    let id = |name: &str| {
        names
            .get(name)
            .unwrap_or_else(|| panic!("no package {name}"))
    };
    assert!(
        edges[id("lore-ir")].is_empty(),
        "lore-ir must not depend on any workspace crate: {:?}",
        edges[id("lore-ir")]
    );
    assert!(edges[id("lore-parser")].contains(id("lore-ir")));
    assert!(edges[id("lore-git")].contains(id("lore-ir")));
    assert!(edges[id("lore-cli")].contains(id("lore-ir")));
    assert!(edges[id("lore-cli")].contains(id("lore-parser")));
    assert!(edges[id("lore-cli")].contains(id("lore-git")));

    if let Some(cycle) = find_cycle(&edges) {
        let labels: Vec<&str> = cycle
            .iter()
            .map(|id| {
                names
                    .iter()
                    .find(|(_, package_id)| *package_id == id)
                    .map(|(name, _)| name.as_str())
                    .unwrap_or(id)
            })
            .collect();
        panic!("Cargo.toml package cycle: {}", labels.join(" -> "));
    }
}
