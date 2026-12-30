//! Written signatures of Go libraries: the standard library from
//! `GOROOT/src` and required modules from the module cache
//! (`GOMODCACHE/<module>@<version>`, the version written in `go.mod`).
//!
//! A value from `httptest.NewServer(r)` has the type written in that
//! function's source (`*Server`). With it, `ts.Close()` is known to run
//! `net/http/httptest` code instead of an unknown target. Only what the
//! library source writes is used: result types of functions and methods and
//! the types of struct fields, each as `@<import path>.<Type>`. Without a Go
//! toolchain nothing is read and those calls stay unknown.
//!
//! The facts depend only on the toolchain's sources, so they are cached per
//! GOROOT and Go version under the user cache directory.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use lore_ir::{UnitId, UnitKind};
use lore_parser::{go_library_returns, FieldType, FunctionReturn, UseDecl};

use crate::call_graph::CrateMap;

/// Packages whose result types are followed, counted from the ones the
/// workspace imports (`net/http` -> `net/url` -> ...).
const MAX_DEPTH: usize = 3;

/// Bump when what is read from a package changes.
const LIBRARY_CACHE_VERSION: u32 = 1;

/// One package's facts as stored: `(owner, name, type, is_field)`.
type PackageFacts = Vec<(Option<String>, String, String, bool)>;

#[derive(Debug, Default)]
pub(crate) struct GoLibraryFacts {
    /// `(import path, function name, result type)`.
    pub(crate) fn_returns: Vec<(String, String, String)>,
    /// Method results keyed by the `@<import>.<Type>` owner.
    pub(crate) method_returns: Vec<FunctionReturn>,
    /// Struct fields keyed by the `@<import>.<Type>` owner.
    pub(crate) fields: Vec<FieldType>,
}

/// `GOROOT`, else `go env GOROOT`; `None` without a Go toolchain.
fn goroot() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let from_env = std::env::var_os("GOROOT").map(PathBuf::from);
        let root = from_env.or_else(|| {
            let out = std::process::Command::new("go")
                .args(["env", "GOROOT"])
                .output()
                .ok()?;
            let text = String::from_utf8(out.stdout).ok()?;
            let text = text.trim();
            (out.status.success() && !text.is_empty()).then(|| PathBuf::from(text))
        })?;
        root.join("src").is_dir().then_some(root)
    })
    .as_deref()
}

/// `GOMODCACHE`, else `go env GOMODCACHE`.
fn gomodcache() -> Option<&'static Path> {
    static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
    ROOT.get_or_init(|| {
        let from_env = std::env::var_os("GOMODCACHE").map(PathBuf::from);
        let root = from_env.or_else(|| {
            let out = std::process::Command::new("go")
                .args(["env", "GOMODCACHE"])
                .output()
                .ok()?;
            let text = String::from_utf8(out.stdout).ok()?;
            let text = text.trim();
            (out.status.success() && !text.is_empty()).then(|| PathBuf::from(text))
        })?;
        root.is_dir().then_some(root)
    })
    .as_deref()
}

/// The module cache's case encoding: `Azure` -> `!azure`.
fn escape_module_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for c in path.chars() {
        if c.is_ascii_uppercase() {
            out.push('!');
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Where the source of a non-standard import lives: the required module
/// that is the longest prefix of the import path, at its written version.
/// The cache key carries the version; module cache contents are immutable.
fn module_package(import: &str, requirements: &[(String, String)]) -> Option<(PathBuf, String)> {
    let (module, version) = requirements
        .iter()
        .filter(|(m, _)| import == m || import.starts_with(&format!("{m}/")))
        .max_by_key(|(m, _)| m.len())?;
    let rest = import[module.len()..].trim_start_matches('/');
    let dir = gomodcache()?
        .join(format!("{}@{}", escape_module_path(module), version))
        .join(rest);
    Some((dir, format!("{import}@{version}")))
}

/// The Go toolchain's rule: a standard-library import path has no dot in its
/// first element.
fn is_std(import: &str) -> bool {
    let first = import.split('/').next().unwrap_or(import);
    !first.is_empty() && !first.contains('.') && import != "C"
}

fn package_sources(dir: &Path) -> Vec<(String, String)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.extension().is_some_and(|x| x == "go") && !p.to_string_lossy().ends_with("_test.go")
        })
        .collect();
    files.sort();
    files
        .into_iter()
        .filter_map(|p| {
            Some((
                p.to_string_lossy().to_string(),
                std::fs::read_to_string(&p).ok()?,
            ))
        })
        .collect()
}

/// `$XDG_CACHE_HOME/lore` (else `~/.cache/lore`), one file per GOROOT and
/// Go version.
fn cache_path(root: &Path) -> Option<PathBuf> {
    let version = std::fs::read_to_string(root.join("VERSION")).ok()?;
    let version = version.lines().next()?.trim().to_string();
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let key: String = format!("v{LIBRARY_CACHE_VERSION}-{version}-{}", root.display())
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    Some(base.join("lore").join(format!("go-library-{key}.json")))
}

fn read_cache(path: &Path) -> BTreeMap<String, PackageFacts> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn write_cache(path: &Path, cache: &BTreeMap<String, PackageFacts>) {
    let Some(dir) = path.parent() else {
        return;
    };
    let Ok(text) = serde_json::to_string(cache) else {
        return;
    };
    // Write then rename, so a concurrent scan never reads half a file.
    let tmp = dir.join(format!(".go-library-{}.tmp", std::process::id()));
    if std::fs::create_dir_all(dir).is_ok() && std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Packages named by `@<import>.<Type>`.
fn referenced_import(type_name: &str) -> Option<&str> {
    type_name
        .strip_prefix('@')?
        .rsplit_once('.')
        .map(|(import, _)| import)
}

pub(crate) fn load_go_library_facts(
    use_decls: &HashMap<String, Vec<UseDecl>>,
    crate_map: &CrateMap,
) -> GoLibraryFacts {
    let mut facts = GoLibraryFacts::default();
    let requirements: Vec<(String, String)> = crate_map
        .go_requirements()
        .map(|(m, v)| (m.to_string(), v.to_string()))
        .collect();
    let root = goroot();
    let readable = |import: &str| {
        (is_std(import) && root.is_some()) || module_package(import, &requirements).is_some()
    };
    let imported: BTreeSet<String> = use_decls
        .iter()
        .filter(|(file, _)| file.ends_with(".go"))
        .flat_map(|(_, decls)| decls.iter().map(|d| d.path.join("/")))
        .filter(|import| readable(import))
        .collect();
    if imported.is_empty() {
        return facts;
    }
    let cache_file = root.and_then(cache_path);
    let mut cache = cache_file.as_deref().map(read_cache).unwrap_or_default();
    let mut cache_changed = false;
    let mut seen: BTreeSet<String> = imported.clone();
    let mut queue: VecDeque<(String, usize)> = imported.into_iter().map(|i| (i, 0)).collect();
    while let Some((import, depth)) = queue.pop_front() {
        let (dir, cache_key) = if let (true, Some(root)) = (is_std(&import), root) {
            (root.join("src").join(&import), import.clone())
        } else {
            match module_package(&import, &requirements) {
                Some(found) => found,
                None => continue,
            }
        };
        let package = match cache.get(&cache_key) {
            Some(cached) => cached.clone(),
            None => {
                let sources = package_sources(&dir);
                let read: PackageFacts = go_library_returns(&import, &sources)
                    .into_iter()
                    .map(|r| (r.owner, r.name, r.type_name, r.is_field))
                    .collect();
                // An absent package (module not downloaded) is not cached:
                // a later download must be read.
                if !sources.is_empty() {
                    cache.insert(cache_key, read.clone());
                    cache_changed = true;
                }
                read
            }
        };
        for (owner, name, type_name, is_field) in package {
            if depth + 1 < MAX_DEPTH {
                if let Some(next) = referenced_import(&type_name).filter(|i| readable(i)) {
                    if seen.insert(next.to_string()) {
                        queue.push_back((next.to_string(), depth + 1));
                    }
                }
            }
            match (owner, is_field) {
                (Some(owner), true) => facts.fields.push(FieldType {
                    owner_type: owner,
                    field: name,
                    type_name,
                    generic_param: false,
                    generic_index: None,
                }),
                (Some(owner), false) => facts.method_returns.push(FunctionReturn {
                    unit_id: UnitId::from_stable_parts(
                        UnitKind::Method,
                        &format!("go-library:{import}"),
                        &format!("{owner}.{name}"),
                    ),
                    name,
                    owner_type: Some(owner),
                    type_name,
                    wrapper: None,
                }),
                (None, _) => facts.fn_returns.push((import.clone(), name, type_name)),
            }
        }
    }
    if cache_changed {
        if let Some(path) = &cache_file {
            write_cache(path, &cache);
        }
    }
    facts
}
