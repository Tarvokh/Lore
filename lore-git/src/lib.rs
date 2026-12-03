//! `lore-git`: the deterministic bridge from git history into `lore-ir`.
//!
//! `lore-ir` already models `ReasonSource::CommitMessage` and
//! [`Reason::from_commit`], but nothing produced those reasons. This crate
//! does — without putting I/O or wall-clock into the IR itself.
//!
//! The conversion is deliberately split in two:
//!
//! - [`parse_git_log`] / [`reasons_from_commits`] are **pure** and are what
//!   the tests exercise.
//! - [`commits_for_path`] is the thin, fallible git invocation.
//!
//! No timestamps are stored: a `Reason` derived from a commit carries the
//! commit subject, provenance, calibrated confidence and the author's stable
//! [`DeveloperId`].

use std::env;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use lore_ir::{DeveloperId, Reason};
use thiserror::Error;

/// Git pretty-format used by [`commits_for_path`].
///
/// `%x1f` is ASCII Unit Separator: it cannot occur in a hash, author name,
/// email or subject in practice, unlike commas or tabs.
pub const LOG_FORMAT: &str = "%H%x1f%an%x1f%ae%x1f%s";

const FIELD_SEP: char = '\x1f';

#[derive(Debug, Error)]
pub enum GitError {
    #[error("failed to run git (add it to PATH or set LORE_GIT): {0}")]
    Spawn(#[from] std::io::Error),
    #[error("git log failed: {0}")]
    Log(String),
    #[error("git output is not valid UTF-8")]
    Encoding,
}

/// One commit as harvested from `git log`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Commit {
    pub hash: String,
    pub author_name: String,
    pub author_email: String,
    pub subject: String,
}

/// Parse the output of `git log --format=LOG_FORMAT`.
///
/// Malformed records are skipped rather than failing the whole harvest, so a
/// single odd author line cannot destroy otherwise valid reasons.
#[must_use]
pub fn parse_git_log(output: &str) -> Vec<Commit> {
    let mut commits = Vec::new();
    for line in output.lines() {
        let mut fields = line.splitn(4, FIELD_SEP);
        let (Some(hash), Some(name), Some(email), Some(subject)) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let (hash, name, email, subject) = (hash.trim(), name.trim(), email.trim(), subject.trim());
        if hash.is_empty() || subject.is_empty() {
            continue;
        }
        commits.push(Commit {
            hash: hash.to_string(),
            author_name: name.to_string(),
            author_email: email.to_string(),
            subject: subject.to_string(),
        });
    }
    commits
}

/// Convert commits into deterministic `Reason`s.
///
/// An invalid author email is not fatal: the reason is kept with no author,
/// because the commit message still explains *why* the code changed.
#[must_use]
pub fn reasons_from_commits(commits: &[Commit], limit: usize) -> Vec<Reason> {
    commits
        .iter()
        .take(limit)
        .filter_map(|commit| {
            let author = DeveloperId::from_email(&commit.author_email).ok();
            Reason::from_commit(&commit.subject, author).ok()
        })
        .collect()
}

/// Resolve candidate git executables, in priority order.
///
/// `LORE_GIT` is an explicit override and wins outright. Otherwise PATH is
/// tried first, then the standard Windows install locations from environment
/// variables. The getter is injected so this is testable without touching the
/// real environment.
fn git_executables_from(get: impl Fn(&str) -> Option<OsString>) -> Vec<OsString> {
    if let Some(override_path) = get("LORE_GIT") {
        if !override_path.is_empty() {
            return vec![override_path];
        }
    }

    let mut candidates = vec![OsString::from("git")];
    for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        let Some(root) = get(var) else { continue };
        if root.is_empty() {
            continue;
        }
        let root = PathBuf::from(root);
        for relative in [["Git", "cmd", "git.exe"], ["Git", "bin", "git.exe"]] {
            let mut candidate = root.clone();
            for part in relative {
                candidate.push(part);
            }
            candidates.push(candidate.into_os_string());
        }
    }
    candidates
}

fn git_executables() -> Vec<OsString> {
    git_executables_from(|key| env::var_os(key))
}

fn git_command(exe: &OsStr, repo: &Path, path: &str, limit: usize) -> Command {
    let mut command = Command::new(exe);
    command
        .arg("-C")
        .arg(repo)
        .arg("log")
        .arg("--no-merges")
        .arg(format!("--format={LOG_FORMAT}"))
        .arg(format!("-{limit}"))
        .arg("--")
        .arg(path);
    command
}

/// Harvest commits that touched one repository-relative path.
///
/// This is the only I/O in the crate. `--no-merges` keeps subjects meaningful
/// and the result deterministic for a given `HEAD`. A failed executable is
/// skipped in favour of the next candidate; a real `git log` failure is not.
pub fn commits_for_path(repo: &Path, path: &str, limit: usize) -> Result<Vec<Commit>, GitError> {
    let mut spawn_error: Option<std::io::Error> = None;

    for exe in git_executables() {
        let output = match git_command(&exe, repo, path, limit).output() {
            Ok(output) => output,
            Err(err) => {
                spawn_error = Some(err);
                continue;
            }
        };
        if !output.status.success() {
            return Err(GitError::Log(
                String::from_utf8_lossy(&output.stderr).trim().to_string(),
            ));
        }
        let text = String::from_utf8(output.stdout).map_err(|_| GitError::Encoding)?;
        return Ok(parse_git_log(&text));
    }

    // `git_executables` always yields at least PATH's `git`.
    Err(GitError::Spawn(
        spawn_error.expect("at least one git candidate"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lore_ir::ReasonSource;

    fn log() -> String {
        "aaaa1111\x1fAda Lovelace\x1fada@example.com\x1fIntroduce cache\n\
         bbbb2222\x1fBob\x1fbob@example.com\x1fFix off-by-one\n"
            .to_string()
    }

    #[test]
    fn parses_git_log_records() {
        let commits = parse_git_log(&log());
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].hash, "aaaa1111");
        assert_eq!(commits[0].author_name, "Ada Lovelace");
        assert_eq!(commits[0].author_email, "ada@example.com");
        assert_eq!(commits[1].subject, "Fix off-by-one");
    }

    #[test]
    fn skips_malformed_records() {
        let bad = "garbage\n\x1fNoHash\x1fa@b.com\x1fSubject\ncccc3333\x1fC\x1fc@d.com\x1f\n";
        let commits = parse_git_log(bad);
        assert!(commits.is_empty(), "empty hash or subject must be skipped");
    }

    #[test]
    fn reasons_are_deterministic_and_provenanced() {
        let commits = parse_git_log(&log());
        let a = reasons_from_commits(&commits, 10);
        let b = reasons_from_commits(&commits, 10);
        assert_eq!(a, b);
        assert_eq!(a.len(), 2);
        assert_eq!(a[0].source, ReasonSource::CommitMessage);
        assert_eq!(a[0].text, "Introduce cache");
        assert_eq!(a[0].confidence, 0.6);
        assert!(a[0].author.is_some());
    }

    #[test]
    fn invalid_author_email_keeps_the_reason_without_author() {
        let commits = parse_git_log("dddd4444\x1fBad\x1fnot-an-email\x1fStill explains why\n");
        let reasons = reasons_from_commits(&commits, 10);
        assert_eq!(reasons.len(), 1);
        assert!(reasons[0].author.is_none());
        assert_eq!(reasons[0].text, "Still explains why");
    }

    #[test]
    fn limit_is_respected() {
        let commits = parse_git_log(&log());
        assert_eq!(reasons_from_commits(&commits, 1).len(), 1);
        assert!(reasons_from_commits(&commits, 0).is_empty());
    }

    #[test]
    fn commit_reasons_have_no_wall_clock() {
        let reasons = reasons_from_commits(&parse_git_log(&log()), 10);
        for reason in reasons {
            let json = serde_json::to_string(&reason).unwrap();
            assert!(!json.contains("timestamp"));
            assert!(!json.contains("created_at"));
        }
    }

    #[test]
    fn git_override_wins_outright() {
        let get = |key: &str| (key == "LORE_GIT").then(|| OsString::from("C:\\tools\\git.exe"));
        assert_eq!(
            git_executables_from(get),
            vec![OsString::from("C:\\tools\\git.exe")]
        );
    }

    #[test]
    fn windows_fallbacks_follow_path() {
        let get = |key: &str| match key {
            "ProgramFiles" => Some(OsString::from("C:\\Program Files")),
            "ProgramFiles(x86)" => Some(OsString::from("C:\\Program Files (x86)")),
            _ => None,
        };
        let candidates = git_executables_from(get);
        assert_eq!(candidates[0], OsString::from("git"), "PATH must win");
        let joined = candidates
            .iter()
            .map(|c| c.to_string_lossy().replace('\\', "/"))
            .collect::<Vec<_>>();
        assert!(joined
            .iter()
            .any(|c| c.contains("Program Files/Git/cmd/git.exe")));
        assert!(joined
            .iter()
            .any(|c| c.contains("Program Files (x86)/Git/cmd/git.exe")));
    }

    #[test]
    fn git_executables_always_has_a_candidate() {
        assert!(!git_executables().is_empty());
    }

    #[test]
    fn commits_for_path_works_on_this_repository() {
        fn git_available() -> bool {
            git_executables().iter().any(|exe| {
                Command::new(exe)
                    .arg("--version")
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false)
            })
        }
        if !git_available() {
            eprintln!("skip: no git executable found");
            return;
        }
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crate lives inside the workspace");
        let result = commits_for_path(repo, "lore-ir/src/reason.rs", 5);
        assert!(result.is_ok(), "git invocation failed: {result:?}");
    }
}
