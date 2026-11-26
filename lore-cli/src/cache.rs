use std::fs;
use std::path::{Path, PathBuf};

use lore_ir::ContentHash;
use serde::{Deserialize, Serialize};

use crate::error::CliError;

pub(crate) const CACHE_SCHEMA_VERSION: u32 = 2;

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
