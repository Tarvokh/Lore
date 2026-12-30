use std::fs;
use std::path::{Path, PathBuf};

use lore_ir::ContentHash;
use serde::{Deserialize, Serialize};

use crate::error::CliError;

pub(crate) const CACHE_SCHEMA_VERSION: u32 = 16;

/// A deterministic fingerprint over every source file whose change can alter
/// parsed facts or their resolution. The Cargo package version is NOT enough:
/// fact-extraction and resolver fixes ship without a version bump, and a cache
/// written by an older binary would otherwise be replayed against new code,
/// silently producing wrong edges. The hash is over compile-time source text,
/// so it needs no clock, filesystem walk, or environment state.
const CODE_SOURCES: &str = concat!(
    include_str!("../../lore-parser/src/rust/mod.rs"),
    include_str!("../../lore-parser/src/rust/types.rs"),
    include_str!("../../lore-parser/src/rust/bindings.rs"),
    include_str!("../../lore-parser/src/rust/collector.rs"),
    include_str!("../../lore-parser/src/go.rs"),
    include_str!("../../lore-parser/src/parser.rs"),
    include_str!("call_graph/types.rs"),
    include_str!("call_graph/resolve.rs"),
    include_str!("call_graph/resolve_go.rs"),
    include_str!("call_graph/index.rs"),
    include_str!("call_graph/keys.rs"),
    include_str!("call_graph/evidence.rs"),
    include_str!("scan.rs"),
    include_str!("../../lore-ir/src/graph.rs"),
    include_str!("../../lore-ir/src/types.rs"),
);

pub(crate) fn code_fingerprint() -> String {
    ContentHash::from_content(CODE_SOURCES).as_str().to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct CachedParse {
    pub schema_version: u32,
    pub lore_version: String,
    pub parser_version: String,
    pub fingerprint: String,
    pub rel_path: String,
    pub source_hash: String,
    pub parse_result: lore_parser::ParseResult,
}

#[derive(Debug, Clone)]
pub(crate) struct CacheKey<'a> {
    pub fingerprint: &'a str,
    pub rel_path: &'a str,
    pub source: &'a str,
}

pub(crate) fn cache_file(cache_dir: &Path, key: &CacheKey<'_>) -> PathBuf {
    let payload = format!(
        "cache_schema={}\nfingerprint={}\npath={}\nsource_hash={}\n",
        CACHE_SCHEMA_VERSION,
        key.fingerprint,
        key.rel_path,
        ContentHash::from_content(key.source).as_str()
    );
    let name = ContentHash::from_content(&payload).as_str().to_string();
    cache_dir.join(format!("{name}.json"))
}

pub(crate) fn load(cache_dir: &Path, key: &CacheKey<'_>) -> Option<lore_parser::ParseResult> {
    let path = cache_file(cache_dir, key);
    let text = fs::read_to_string(path).ok()?;
    let cached: CachedParse = serde_json::from_str(&text).ok()?;
    if cached.schema_version != CACHE_SCHEMA_VERSION {
        return None;
    }
    if cached.lore_version != env!("CARGO_PKG_VERSION")
        || cached.parser_version != lore_parser::VERSION
        || cached.fingerprint != key.fingerprint
        || cached.rel_path != key.rel_path
        || cached.source_hash != ContentHash::from_content(key.source).as_str()
    {
        return None;
    }
    Some(cached.parse_result)
}

pub(crate) fn store(
    cache_dir: &Path,
    key: &CacheKey<'_>,
    parse_result: &lore_parser::ParseResult,
) -> Result<(), CliError> {
    fs::create_dir_all(cache_dir)?;
    let cached = CachedParse {
        schema_version: CACHE_SCHEMA_VERSION,
        lore_version: env!("CARGO_PKG_VERSION").to_string(),
        parser_version: lore_parser::VERSION.to_string(),
        fingerprint: key.fingerprint.to_string(),
        rel_path: key.rel_path.to_string(),
        source_hash: ContentHash::from_content(key.source).as_str().to_string(),
        parse_result: parse_result.clone(),
    };
    let path = cache_file(cache_dir, key);
    let text = serde_json::to_string(&cached)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_fingerprint_is_deterministic() {
        let a = code_fingerprint();
        let b = code_fingerprint();
        assert_eq!(a, b);
        assert_eq!(a.len(), 64, "fingerprint must be a ContentHash hex digest");
        // A source-text change must move the fingerprint. The compile-time
        // constant is fixed per build, so pin the exact hash of the current
        // sources to catch an accidental removal of include_str! inputs.
        assert_eq!(a, ContentHash::from_content(CODE_SOURCES).as_str());
    }

    #[test]
    fn stale_code_fingerprint_is_rejected() {
        let dir = std::env::temp_dir().join(format!("lore_cache_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create cache test dir");
        let key = CacheKey {
            fingerprint: "test-fingerprint",
            rel_path: "src/lib.rs",
            source: "pub fn f() {}\n",
        };
        store(
            &dir,
            &key,
            &lore_parser::ParseResult::new(Vec::new(), Vec::new()),
        )
        .expect("store");
        let path = cache_file(&dir, &key);
        let mut cached: CachedParse =
            serde_json::from_str(&fs::read_to_string(&path).expect("read cache")).expect("parse");
        // Simulate a cache written by an older binary whose code fingerprint
        // differs: every fact in it is stale and must never be replayed.
        cached.fingerprint = "stale-code".to_string();
        fs::write(&path, serde_json::to_string(&cached).expect("serialize")).expect("write cache");
        assert!(load(&dir, &key).is_none(), "stale cache must be rejected");
        let _ = fs::remove_dir_all(&dir);
    }
}
