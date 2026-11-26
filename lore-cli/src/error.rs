use thiserror::Error;

/// Fatal CLI failures. Per-file read/parse/edge problems are never fatal:
/// they print a `warn:` line to stderr and the scan continues.
#[derive(Debug, Error)]
pub enum CliError {
    /// The scan root does not exist.
    #[error("path not found: {0}")]
    PathNotFound(String),
    /// Any other I/O failure while inspecting the scan root.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// No identity root: neither `--root` nor a `.git` ancestor was found.
    #[error("no identity root: {0}")]
    NoIdentityRoot(String),
    /// A file is not under the identity root, so no stable ID is possible.
    #[error("file is not under the identity root: {0}")]
    NotUnderRoot(String),
    /// A path cannot be a stable root-relative identity.
    #[error("invalid identity path: {0}")]
    InvalidPath(String),
    /// Invalid JSON in diff command.
    #[error("invalid JSON in {0}: {1}")]
    Json(String, String),
    /// Git history harvest failed.
    #[error("git error: {0}")]
    Git(String),
    /// Invalid config/TOML file.
    #[error("invalid config in {0}: {1}")]
    Config(String, String),
    /// File is not a LORE scan JSON with units[].
    #[error("not a LORE scan JSON with units[]: {0}")]
    NotScanJson(String),
    /// Duplicate unit ids in one scan JSON file.
    #[error("duplicate unit id {0} in {1}")]
    DuplicateUnitId(String, String),
}
