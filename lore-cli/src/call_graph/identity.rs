//! Crate identity, sourced from `cargo metadata` whenever available.
//!
//! The path-based helpers stay as a documented fallback for scans of single
//! files or trees without a Cargo manifest. When metadata is present, the
//! crate name comes from the target name Cargo reports — never from string
//! manipulation of a directory name.

use std::path::Path;

/// Where a crate/module name came from. Reported in edge evidence so a reader
/// can tell a Cargo-backed, Go-module-backed, or path-backed decision apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CrateSource {
    /// Name and source root were read from `cargo metadata`.
    CargoMetadata,
    /// Name and module root were read from a `go.mod` file.
    GoMod,
    /// No metadata was available; the name was derived from the directory
    /// before the last `src` segment.
    PathFallback,
}

/// One Cargo target that defines a crate name for a source tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrateRef {
    /// Rust crate name (target name with `-` mapped to `_`).
    pub(crate) name: String,
    /// Raw `targets[].name` from Cargo metadata.
    pub(crate) target_name: String,
    /// Source directory relative to the scan root, `/`-separated.
    pub(crate) src_root: String,
    pub(crate) source: CrateSource,
}

/// Deterministic lookup table built once per scan from `cargo metadata`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CrateMap {
    refs: Vec<CrateRef>,
    /// Additional Go module names mapped to a local src_root by `go.mod replace`.
    /// These are not canonical crate owners; they exist for import resolution.
    replace_refs: Vec<CrateRef>,
    by_dir: std::collections::BTreeMap<String, String>,
    source: CrateSource,
    /// `(module, version)` required by the workspace's `go.mod` files and not
    /// replaced; a module required at two versions is left out.
    go_requirements: Vec<(String, String)>,
}

impl Default for CrateMap {
    fn default() -> Self {
        Self::path_only()
    }
}

/// Cargo target kinds that define a crate root and therefore a crate name.
/// Shared with the scanner so a proc-macro or custom library target cannot be
/// known to `CrateMap` yet silently omitted from a default scan.
pub(crate) fn metadata_target_defines_crate(kinds: &[&str]) -> bool {
    kinds.iter().any(|kind| {
        matches!(
            *kind,
            "lib" | "bin" | "proc-macro" | "dylib" | "cdylib" | "rlib"
        )
    })
}

impl CrateMap {
    /// Build from the raw `cargo metadata --format-version 1` JSON value.
    /// Crate-defining targets are shared with the scanner; test/example/bench
    /// targets are deliberately ignored.
    pub(crate) fn from_metadata(value: &serde_json::Value, root: &Path) -> Self {
        let mut refs = Vec::new();
        if let Some(packages) = value["packages"].as_array() {
            for pkg in packages {
                let package_name = pkg["name"].as_str().unwrap_or("");
                let Some(targets) = pkg["targets"].as_array() else {
                    continue;
                };
                for target in targets {
                    let kinds: Vec<&str> = target["kind"]
                        .as_array()
                        .map(|arr| arr.iter().filter_map(|v| v.as_str()).collect())
                        .unwrap_or_default();
                    if !metadata_target_defines_crate(&kinds) {
                        continue;
                    }
                    let Some(src_path) = target["src_path"].as_str() else {
                        continue;
                    };
                    let Ok(relative) = Path::new(src_path).strip_prefix(root) else {
                        continue;
                    };
                    let relative = relative.to_string_lossy().replace('\\', "/");
                    let src_root = relative
                        .rsplit_once('/')
                        .map(|(dir, _)| dir.to_string())
                        .unwrap_or_default();
                    let target_name = target["name"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .unwrap_or(package_name);
                    if target_name.is_empty() {
                        continue;
                    }
                    refs.push(CrateRef {
                        name: target_name.replace('-', "_"),
                        target_name: target_name.to_string(),
                        src_root,
                        source: CrateSource::CargoMetadata,
                    });
                }
            }
        }
        // Longest source root first so nested crates win over their parents.
        refs.sort_by(|a, b| {
            let a_len = if a.src_root == "." {
                0
            } else {
                a.src_root.len()
            };
            let b_len = if b.src_root == "." {
                0
            } else {
                b.src_root.len()
            };
            b_len.cmp(&a_len).then_with(|| a.name.cmp(&b.name))
        });
        refs.dedup();

        // Secondary index: the crate directory used by the path fallback.
        // This lets a file outside a target's `src` directory still get the
        // Cargo-declared name when its directory is unambiguous.
        // A directory that names two different targets is ambiguous. Keep it
        // out of the map entirely so a file outside both `src` roots falls
        // through to the explicitly marked path fallback instead of silently
        // borrowing the first crate's Cargo-backed name.
        let mut by_dir: std::collections::BTreeMap<String, Option<String>> =
            std::collections::BTreeMap::new();
        for reference in &refs {
            let dir = reference
                .src_root
                .rsplit('/')
                .next()
                .unwrap_or("")
                .to_string();
            if dir == "src" {
                continue;
            }
            match by_dir.entry(dir) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert(Some(reference.name.clone()));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    if slot.get().as_deref() != Some(reference.name.as_str()) {
                        slot.insert(None);
                    }
                }
            }
        }
        let by_dir = by_dir
            .into_iter()
            .filter_map(|(dir, name)| name.map(|name| (dir, name)))
            .collect();
        Self {
            refs,
            replace_refs: Vec::new(),
            by_dir,
            source: CrateSource::CargoMetadata,
            go_requirements: Vec::new(),
        }
    }

    /// Map used when no metadata is available. All lookups use the path
    /// fallback and the source is recorded as such.
    pub(crate) fn path_only() -> Self {
        Self {
            refs: Vec::new(),
            replace_refs: Vec::new(),
            by_dir: std::collections::BTreeMap::new(),
            source: CrateSource::PathFallback,
            go_requirements: Vec::new(),
        }
    }

    /// Record a `require` of a workspace `go.mod`. A module already recorded
    /// at another version is dropped (which version builds is not proven).
    pub(crate) fn push_go_requirement(&mut self, module: String, version: String) {
        if self
            .go_requirements
            .iter()
            .any(|(m, v)| *m == module && *v != version)
        {
            self.go_requirements.retain(|(m, _)| *m != module);
            self.go_requirements.push((module, String::new()));
        } else if !self.go_requirements.iter().any(|(m, _)| *m == module) {
            self.go_requirements.push((module, version));
        }
    }

    /// Required modules with one proven version.
    pub(crate) fn go_requirements(&self) -> impl Iterator<Item = (&str, &str)> {
        self.go_requirements
            .iter()
            .filter(|(_, v)| !v.is_empty())
            .map(|(m, v)| (m.as_str(), v.as_str()))
    }

    /// Register a Go module root discovered from a `go.mod` file. The module
    /// applies to `.go` files under `src_root` and is reported as `go_mod`.
    pub(crate) fn push_go_module(&mut self, src_root: String, module_name: String) {
        // Normalize Go module paths into key segments so they align with the
        // resolver's ::-separated path model (e.g. example.com/m -> example.com::m).
        let normalized = module_name.replace('/', "::");
        self.refs.push(CrateRef {
            name: normalized.clone(),
            target_name: normalized,
            src_root,
            source: CrateSource::GoMod,
        });
        self.refs.sort_by(|a, b| {
            let a_len = if a.src_root == "." {
                0
            } else {
                a.src_root.len()
            };
            let b_len = if b.src_root == "." {
                0
            } else {
                b.src_root.len()
            };
            b_len.cmp(&a_len).then_with(|| a.name.cmp(&b.name))
        });
        self.refs.dedup();
    }

    /// Register a local Go module alias created by `replace old => ./local`.
    /// The alias allows imports of `module_name` to resolve to files under
    /// `src_root`, but it is not a canonical owner for crate_of_file.
    pub(crate) fn push_go_replace_alias(&mut self, src_root: String, module_name: String) {
        let normalized = module_name.replace('/', "::");
        self.replace_refs.push(CrateRef {
            name: normalized.clone(),
            target_name: normalized,
            src_root,
            source: CrateSource::GoMod,
        });
        self.replace_refs.sort_by(|a, b| {
            let a_len = if a.src_root == "." {
                0
            } else {
                a.src_root.len()
            };
            let b_len = if b.src_root == "." {
                0
            } else {
                b.src_root.len()
            };
            b_len.cmp(&a_len).then_with(|| a.name.cmp(&b.name))
        });
        self.replace_refs.dedup();
    }

    #[cfg(test)]
    pub(crate) fn source(&self) -> CrateSource {
        self.source
    }

    /// Where the crate/module name for one file came from. A tree can have
    /// Cargo metadata for Rust crates and `go.mod` facts for Go modules while
    /// an extra file only matches the path fallback.
    pub(crate) fn source_of_file(&self, file_path: &str) -> CrateSource {
        let normalized = file_path.replace('\\', "/");
        let is_go = normalized.ends_with(".go");
        for reference in &self.refs {
            let root = reference.src_root.as_str();
            if root.is_empty() {
                continue;
            }
            if reference.source == CrateSource::GoMod && !is_go {
                continue;
            }
            let matches =
                root == "." || normalized == root || normalized.starts_with(&format!("{root}/"));
            if matches {
                return reference.source;
            }
        }
        if let Some(dir) = crate_dir_of_path(&normalized) {
            if self.by_dir.contains_key(&dir) {
                return CrateSource::CargoMetadata;
            }
        }
        let _ = self.source;
        CrateSource::PathFallback
    }

    /// Resolve the crate/module name for a scan-relative file path.
    pub(crate) fn crate_of_file(&self, file_path: &str) -> Option<String> {
        let normalized = file_path.replace('\\', "/");
        let is_go = normalized.ends_with(".go");
        for reference in &self.refs {
            let root = reference.src_root.as_str();
            if root.is_empty() {
                continue;
            }
            if reference.source == CrateSource::GoMod && !is_go {
                continue;
            }
            let matches =
                root == "." || normalized == root || normalized.starts_with(&format!("{root}/"));
            if matches {
                return Some(reference.name.clone());
            }
        }
        if let Some(dir) = crate_dir_of_path(&normalized) {
            if let Some(name) = self.by_dir.get(&dir) {
                return Some(name.clone());
            }
        }
        crate_of_file(&normalized)
    }

    /// All crate/module names that apply to a file. Includes canonical names and
    /// Go `replace` aliases that map to the same local src_root.
    pub(crate) fn crate_names_of_file(&self, file_path: &str) -> Vec<String> {
        let normalized = file_path.replace('\\', "/");
        let is_go = normalized.ends_with(".go");
        let mut names: Vec<(String, bool)> = Vec::new(); // (name, is_root_dot)
        let mut go_owner_root: Option<String> = None;
        for reference in self.refs.iter().chain(self.replace_refs.iter()) {
            let root = reference.src_root.as_str();
            if root.is_empty() {
                continue;
            }
            if reference.source == CrateSource::GoMod && !is_go {
                continue;
            }
            let is_dot = root == ".";
            let matches =
                is_dot || normalized == root || normalized.starts_with(&format!("{root}/"));
            if !matches || names.iter().any(|(n, _)| n == &reference.name) {
                continue;
            }
            if is_go && reference.source == CrateSource::GoMod {
                if go_owner_root.as_deref().is_none() && !is_dot {
                    go_owner_root = Some(root.to_string());
                }
                if let Some(owner) = go_owner_root.as_deref() {
                    if !is_dot && root != owner {
                        continue;
                    }
                }
            }
            names.push((
                reference.name.clone(),
                is_dot && reference.source == CrateSource::GoMod,
            ));
        }
        let has_specific_gomod = names.iter().any(|(_, is_dot)| !*is_dot);
        if has_specific_gomod {
            names.retain(|(_, is_dot)| !*is_dot);
        }
        let mut names: Vec<String> = names.into_iter().map(|(n, _)| n).collect();
        if names.is_empty() {
            if let Some(dir) = crate_dir_of_path(&normalized) {
                if let Some(name) = self.by_dir.get(&dir) {
                    names.push(name.clone());
                }
            }
        }
        if names.is_empty() {
            if let Some(name) = crate_of_file(&normalized) {
                names.push(name);
            }
        }
        names
    }

    pub(crate) fn src_root_of_file(&self, file_path: &str) -> Option<String> {
        let normalized = file_path.replace('\\', "/");
        let is_go = normalized.ends_with(".go");
        for reference in self.refs.iter().chain(self.replace_refs.iter()) {
            let root = reference.src_root.as_str();
            if root.is_empty() {
                continue;
            }
            if reference.source == CrateSource::GoMod && !is_go {
                continue;
            }
            let matches =
                root == "." || normalized == root || normalized.starts_with(&format!("{root}/"));
            if matches {
                return Some(root.to_string());
            }
        }
        None
    }

    /// Go module source root for a file, if the file belongs to a `go.mod` module.
    /// Returned root is scan-relative with `/` separators, or "." for repo root.
    pub(crate) fn go_module_src_root(&self, file_path: &str) -> Option<&str> {
        let normalized = file_path.replace('\\', "/");
        if !normalized.ends_with(".go") {
            return None;
        }
        for reference in &self.refs {
            if reference.source != CrateSource::GoMod {
                continue;
            }
            let root = reference.src_root.as_str();
            if root.is_empty() {
                continue;
            }
            let matches =
                root == "." || normalized == root || normalized.starts_with(&format!("{root}/"));
            if matches {
                return Some(root);
            }
        }
        None
    }

    /// Whether the path starts with a known Go module crate name.
    pub(crate) fn path_starts_with_go_module(&self, path: &[String]) -> bool {
        for reference in self.refs.iter().chain(self.replace_refs.iter()) {
            if reference.source != CrateSource::GoMod {
                continue;
            }
            let segs: Vec<&str> = reference.name.split("::").collect();
            if path.len() >= segs.len() && segs.iter().zip(path.iter()).all(|(a, b)| a == b) {
                return true;
            }
        }
        false
    }

    pub(crate) fn refs(&self) -> &[CrateRef] {
        &self.refs
    }
}

/// Directory immediately before the last `src` segment, verbatim (hyphens
/// kept). Used only as a lookup key into the Cargo-backed `by_dir` map.
fn crate_dir_of_path(file_path: &str) -> Option<String> {
    let parts: Vec<&str> = file_path.split('/').collect();
    let src = parts.iter().rposition(|part| *part == "src")?;
    if src == 0 {
        return None;
    }
    let dir = parts[src - 1];
    if dir.is_empty() {
        None
    } else {
        Some(dir.to_string())
    }
}

/// Module/package path implied by a source file path.
///
/// Rust: `src/locale.rs` -> `["locale"]`, `src/a/mod.rs` -> `["a"]`,
/// `crate/src/a/b.rs` -> `["a", "b"]`.
/// Go: the package is the containing directory relative to the owning Go module
/// root when known; `sub/lib/lib.go` in module rooted at `sub` -> `["lib"]`.
/// Go files do not use Rust `src`/`mod.rs` layout.
pub(crate) fn file_module_segments(file_path: &str, crate_map: &CrateMap) -> Vec<String> {
    let normalized = file_path.replace('\\', "/");
    let is_go = normalized.ends_with(".go");
    let parts: Vec<&str> = normalized.split('/').collect();
    if is_go {
        let rel = if let Some(root) = crate_map.go_module_src_root(&normalized) {
            if root == "." {
                normalized.as_str()
            } else if let Some(stripped) = normalized.strip_prefix(&format!("{root}/")) {
                stripped
            } else {
                normalized.as_str()
            }
        } else {
            normalized.as_str()
        };
        let mut segments: Vec<String> = rel
            .split('/')
            .filter(|part| !part.is_empty())
            .map(|part| part.to_string())
            .collect();
        if segments.is_empty() {
            return Vec::new();
        }
        // Go package is the containing directory, not the file name.
        segments.pop();
        return segments;
    }
    // A crate's root file fixes where its module tree starts. Cargo metadata
    // records that directory, which need not be called `src`
    // (`[[bin]] path = "crates/core/main.rs"`). Without metadata, fall back
    // to the last `src` segment.
    let declared_root = crate_map
        .src_root_of_file(&normalized)
        .filter(|root| !root.is_empty() && root != ".")
        .filter(|root| normalized.starts_with(&format!("{root}/")))
        .map(|root| root.split('/').count());
    let start = declared_root.unwrap_or_else(|| {
        parts
            .iter()
            .rposition(|part| *part == "src")
            .map_or(0, |idx| idx + 1)
    });
    let mut segments: Vec<String> = parts[start..]
        .iter()
        .filter(|part| !part.is_empty())
        .map(|part| part.to_string())
        .collect();
    if segments.is_empty() {
        return Vec::new();
    }
    if segments.last().is_some_and(|last| last == "mod.rs") {
        segments.pop();
    } else if let Some(last) = segments.last_mut() {
        if last.ends_with(".rs") {
            last.truncate(last.len() - 3);
        }
    }
    segments.retain(|s| s != "lib" && s != "main");
    segments
}

/// Crate name for any file under a crate root, e.g.
/// `crates/a/src/components.rs` -> `a`. The directory immediately before the
/// last `src` segment is the crate directory; hyphens become underscores as
/// in Rust crate names. Returns `None` when the file is not under a crate
/// directory (e.g. a standalone `src/main.rs`).
pub(crate) fn crate_of_file(file_path: &str) -> Option<String> {
    let normalized = file_path.replace('\\', "/");
    let parts: Vec<&str> = normalized.split('/').collect();
    let src = parts.iter().rposition(|part| *part == "src")?;
    if src == 0 {
        return None;
    }
    let crate_dir = parts[src - 1];
    if crate_dir.is_empty() {
        return None;
    }
    Some(crate_dir.replace('-', "_"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn module_path_starts_at_the_declared_crate_root_not_at_a_src_directory() {
        let value = serde_json::json!({
            "packages": [{
                "name": "ripgrep",
                "targets": [{"name": "rg", "kind": ["bin"], "src_path": "/ws/crates/core/main.rs"}],
            }]
        });
        let map = CrateMap::from_metadata(&value, Path::new("/ws"));
        assert_eq!(
            file_module_segments("crates/core/flags/defs.rs", &map),
            vec!["flags".to_string(), "defs".to_string()]
        );
        assert!(file_module_segments("crates/core/main.rs", &map).is_empty());
        // Without metadata the `src` convention still applies.
        assert_eq!(
            file_module_segments("crates/a/src/x/mod.rs", &CrateMap::path_only()),
            vec!["x".to_string()]
        );
    }

    fn metadata(src_path: &str, target_name: &str, kind: &str) -> serde_json::Value {
        serde_json::json!({
            "packages": [{
                "name": "package-name",
                "targets": [{
                    "name": target_name,
                    "kind": [kind],
                    "src_path": src_path,
                }],
            }],
        })
    }

    const ROOT: &str = "C:/work/root";

    #[test]
    fn cargo_name_wins_over_a_lying_directory() {
        let value = metadata(
            "C:/work/root/crates/fake_dir/src/lib.rs",
            "real_crate_name",
            "lib",
        );
        let map = CrateMap::from_metadata(&value, Path::new(ROOT));
        assert_eq!(map.source(), CrateSource::CargoMetadata);
        assert_eq!(
            map.crate_of_file("crates/fake_dir/src/component.rs")
                .as_deref(),
            Some("real_crate_name")
        );
    }

    #[test]
    fn hyphenated_target_name_is_normalized_like_rust_crate_names() {
        let value = metadata("C:/work/root/crates/a/src/main.rs", "my-tool", "bin");
        let map = CrateMap::from_metadata(&value, Path::new(ROOT));
        assert_eq!(
            map.crate_of_file("crates/a/src/cli.rs").as_deref(),
            Some("my_tool")
        );
    }

    #[test]
    fn longest_source_root_wins_for_nested_crates() {
        let value = serde_json::json!({
            "packages": [
                { "name": "outer", "targets": [{ "name": "outer", "kind": ["lib"], "src_path": "C:/work/root/src/lib.rs" }] },
                { "name": "inner", "targets": [{ "name": "inner_tool", "kind": ["bin"], "src_path": "C:/work/root/src/tools/inner/src/main.rs" }] },
            ],
        });
        let map = CrateMap::from_metadata(&value, Path::new(ROOT));
        assert_eq!(
            map.crate_of_file("src/tools/inner/src/main.rs").as_deref(),
            Some("inner_tool")
        );
        assert_eq!(map.crate_of_file("src/model.rs").as_deref(), Some("outer"));
    }

    #[test]
    fn colliding_crate_directories_are_not_treated_as_cargo_facts() {
        let value = serde_json::json!({
            "packages": [
                { "name": "one", "targets": [{ "name": "one", "kind": ["lib"], "src_path": "C:/work/root/crates/one/foo/src/lib.rs" }] },
                { "name": "two", "targets": [{ "name": "two", "kind": ["lib"], "src_path": "C:/work/root/crates/two/foo/src/lib.rs" }] },
            ],
        });
        let map = CrateMap::from_metadata(&value, Path::new(ROOT));
        // Inside a declared src root the Cargo name is still a fact.
        assert_eq!(
            map.crate_of_file("crates/two/foo/src/model.rs").as_deref(),
            Some("two")
        );
        // An unrelated file with the same directory name must fall back to
        // the path-derived name, never to "one" just because it was first.
        assert_eq!(
            map.crate_of_file("external/foo/src/model.rs").as_deref(),
            Some("foo")
        );
    }

    #[test]
    fn path_only_reports_fallback_and_uses_the_directory() {
        let map = CrateMap::path_only();
        assert_eq!(map.source(), CrateSource::PathFallback);
        assert_eq!(
            map.crate_of_file("crates/some-crate/src/a.rs").as_deref(),
            Some("some_crate")
        );
    }

    #[test]
    fn test_and_example_targets_do_not_define_crate_names() {
        let value = metadata("C:/work/root/tests/integration.rs", "not_a_crate", "test");
        let map = CrateMap::from_metadata(&value, Path::new(ROOT));
        assert!(map.crate_of_file("tests/helper.rs").is_none());
    }

    #[test]
    fn go_module_root_assigns_go_files() {
        let mut map = CrateMap::path_only();
        map.push_go_module("services/api".to_string(), "example.com/api".to_string());
        assert_eq!(
            map.crate_of_file("services/api/main.go").as_deref(),
            Some("example.com::api")
        );
        assert_eq!(
            map.source_of_file("services/api/main.go"),
            CrateSource::GoMod
        );
        assert_eq!(map.crate_of_file("services/api/main.rs"), None);
    }
}
