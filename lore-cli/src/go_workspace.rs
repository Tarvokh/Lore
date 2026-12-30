//! Go build-constraint evaluation and `go.mod` / `go.work` workspace discovery.
//!
//! Extracted from `scan.rs` to keep language-specific workspace resolution
//! isolated from the core scan orchestration pipeline.

use std::fs;
use std::path::Path;

use walkdir::WalkDir;

use crate::scan::is_skip_dir_name;

#[derive(Clone, Debug, Default)]
pub(crate) struct GoBuildContext {
    pub goos: Option<String>,
    pub goarch: Option<String>,
    pub tags: std::collections::BTreeSet<String>,
}

impl GoBuildContext {
    pub fn from_args(goos: Option<&str>, goarch: Option<&str>, tags: &[String]) -> Self {
        Self {
            goos: goos.map(|s| s.to_ascii_lowercase()),
            goarch: goarch.map(|s| s.to_ascii_lowercase()),
            tags: tags.iter().map(|s| s.to_ascii_lowercase()).collect(),
        }
    }
    pub fn active(&self) -> bool {
        self.goos.is_some() || self.goarch.is_some() || !self.tags.is_empty()
    }
    pub fn has_tag(&self, tag: &str) -> bool {
        let t = tag.to_ascii_lowercase();
        if self.goos.as_deref() == Some(t.as_str()) {
            return true;
        }
        if self.goarch.as_deref() == Some(t.as_str()) {
            return true;
        }
        self.tags.contains(&t)
    }
}

fn eval_go_old_build_line(line: &str, ctx: &GoBuildContext) -> Option<bool> {
    let rest = line.trim().strip_prefix("// +build")?.trim();
    if rest.is_empty() {
        return None;
    }
    let mut any_or = false;
    for term in rest.split_whitespace() {
        let mut all_and = true;
        let mut saw = false;
        for tag in term.split(',') {
            let tag = tag.trim();
            if tag.is_empty() {
                continue;
            }
            saw = true;
            if tag == "ignore" {
                all_and = false;
                continue;
            }
            let neg = tag.strip_prefix('!');
            let name = neg.unwrap_or(tag);
            let has = ctx.has_tag(name);
            let ok = if neg.is_some() { !has } else { has };
            if !ok {
                all_and = false;
            }
        }
        if saw && all_and {
            any_or = true;
        }
    }
    Some(any_or)
}

pub(crate) fn is_go_build_excluded(source: &str, ctx: &GoBuildContext) -> bool {
    let mut old_lines: Vec<&str> = Vec::new();
    let mut saw_go_build = false;
    for line in source.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            if saw_go_build || !old_lines.is_empty() {
                continue;
            }
            continue;
        }
        if let Some(expr) = trimmed.strip_prefix("//go:build") {
            let expr = expr.trim();
            if !ctx.active() {
                return true;
            }
            return !matches!(eval_go_build_expr(expr, ctx), Some(true));
        }
        if trimmed.starts_with("// +build") {
            saw_go_build = false;
            old_lines.push(trimmed);
            continue;
        }
        if trimmed.starts_with("//") {
            continue;
        }
        break; // package or code
    }
    if old_lines.is_empty() {
        return false;
    }
    if !ctx.active() {
        return true;
    }
    for l in old_lines {
        match eval_go_old_build_line(l, ctx) {
            Some(true) => {}
            _ => return true,
        }
    }
    false
}

fn eval_go_build_expr(expr: &str, ctx: &GoBuildContext) -> Option<bool> {
    let spaced = expr.replace('(', " ( ").replace(')', " ) ");
    let tokens: Vec<&str> = spaced.split_whitespace().collect();
    let mut p = 0usize;
    fn parse_or(t: &[&str], p: &mut usize, ctx: &GoBuildContext) -> Option<bool> {
        let mut v = parse_and(t, p, ctx)?;
        while *p < t.len() && t[*p] == "||" {
            *p += 1;
            let r = parse_and(t, p, ctx)?;
            v = v || r;
        }
        Some(v)
    }
    fn parse_and(t: &[&str], p: &mut usize, ctx: &GoBuildContext) -> Option<bool> {
        let mut v = parse_unary(t, p, ctx)?;
        while *p < t.len() && t[*p] == "&&" {
            *p += 1;
            let r = parse_unary(t, p, ctx)?;
            v = v && r;
        }
        Some(v)
    }
    fn parse_unary(t: &[&str], p: &mut usize, ctx: &GoBuildContext) -> Option<bool> {
        if *p >= t.len() {
            return None;
        }
        if t[*p] == "!" {
            *p += 1;
            return Some(!parse_unary(t, p, ctx)?);
        }
        if t[*p] == "(" {
            *p += 1;
            let v = parse_or(t, p, ctx)?;
            if *p >= t.len() || t[*p] != ")" {
                return None;
            }
            *p += 1;
            return Some(v);
        }
        let tag = t[*p];
        *p += 1;
        if tag == "ignore" {
            return Some(false);
        } // never satisfied
        Some(ctx.has_tag(tag))
    }
    let v = parse_or(&tokens, &mut p, ctx)?;
    if p != tokens.len() {
        return None;
    }
    Some(v)
}

pub(crate) fn is_go_filename_constrained(rel_path: &str, ctx: &GoBuildContext) -> bool {
    let name = rel_path.rsplit(['/', '\\']).next().unwrap_or(rel_path);
    let Some(stem) = name.strip_suffix(".go") else {
        return false;
    };
    let check = |os: Option<&str>, arch: Option<&str>| -> bool {
        if !ctx.active() {
            return true;
        }
        if let Some(os) = os {
            match &ctx.goos {
                Some(g) if g == os => {}
                Some(_) => return true,
                None => return true,
            }
        }
        if let Some(arch) = arch {
            match &ctx.goarch {
                Some(g) if g == arch => {}
                Some(_) => return true,
                None => return true,
            }
        }
        false
    };
    let stem_check = stem.strip_suffix("_test").unwrap_or(stem);
    let parts: Vec<&str> = stem_check.rsplitn(3, '_').collect();
    match parts.as_slice() {
        [a, b, _rest] if is_goos(b) && is_goarch(a) => check(Some(b), Some(a)),
        [a, b, _rest] if is_goarch(b) && is_goos(a) => check(Some(a), Some(b)),
        [a, _rest, ..] if is_goos(a) => check(Some(a), None),
        [a, _rest, ..] if is_goarch(a) => check(None, Some(a)),
        _ => false,
    }
}

fn is_goos(s: &str) -> bool {
    matches!(
        s,
        "aix"
            | "android"
            | "darwin"
            | "dragonfly"
            | "freebsd"
            | "hurd"
            | "illumos"
            | "ios"
            | "js"
            | "linux"
            | "nacl"
            | "netbsd"
            | "openbsd"
            | "plan9"
            | "solaris"
            | "windows"
            | "zos"
            | "wasip1"
    )
}

fn is_goarch(s: &str) -> bool {
    matches!(
        s,
        "386"
            | "amd64"
            | "amd64p32"
            | "arm"
            | "arm64"
            | "arm64be"
            | "armbe"
            | "loong64"
            | "mips"
            | "mips64"
            | "mips64le"
            | "mips64p32"
            | "mips64p32le"
            | "mipsle"
            | "ppc"
            | "ppc64"
            | "ppc64le"
            | "riscv"
            | "riscv64"
            | "s390"
            | "s390x"
            | "sparc"
            | "sparc64"
            | "wasm"
    )
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GoModuleInfo {
    pub(crate) src_root: String,
    pub(crate) module_name: String,
    pub(crate) requires: Vec<String>,
    /// `(module, version)` of each `require` line, for reading the required
    /// module's source from the module cache.
    pub(crate) require_versions: Vec<(String, String)>,
    /// (replaced_module, local_directory_relative_to_scan_root)
    pub(crate) replace_locals: Vec<(String, String)>,
    /// (replaced_module, replacement_module_path) for module-path replaces.
    /// Applied only when the replacement module is known locally in the scan.
    pub(crate) replace_modules: Vec<(String, String)>,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GoWorkInfo {
    pub(crate) src_root: String,
    #[allow(dead_code)]
    pub(crate) uses: Vec<String>,
    pub(crate) replace_locals: Vec<(String, String)>,
    pub(crate) replace_modules: Vec<(String, String)>,
}

type GoModParse = (
    String,
    Vec<String>,
    Vec<(String, String)>,
    Vec<(String, String)>,
);

/// `(module, version)` of every `require` entry of a `go.mod`.
pub(crate) fn parse_go_mod_require_versions(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut in_block = false;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        let entry = if in_block {
            if line.starts_with(')') {
                in_block = false;
                continue;
            }
            line
        } else if let Some(rest) = line.strip_prefix("require") {
            let rest = rest.trim();
            if rest == "(" {
                in_block = true;
                continue;
            }
            rest
        } else {
            continue;
        };
        let mut parts = entry.split_whitespace();
        if let (Some(module), Some(version)) = (parts.next(), parts.next()) {
            out.push((module.to_string(), version.to_string()));
        }
    }
    out.sort();
    out.dedup();
    out
}

pub(crate) fn parse_go_mod(text: &str) -> Option<GoModParse> {
    let mut module_name = None;
    let mut requires = Vec::new();
    let mut replace_locals: Vec<(String, String)> = Vec::new();
    let mut replace_modules: Vec<(String, String)> = Vec::new();
    let mut in_require_block = false;
    let mut in_replace_block = false;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if in_require_block {
            if line.starts_with(')') {
                in_require_block = false;
                continue;
            }
            let mut parts = line.split_whitespace();
            if let Some(path) = parts.next() {
                if !path.is_empty() {
                    requires.push(path.to_string());
                }
            }
            continue;
        }
        if in_replace_block {
            if line.starts_with(')') {
                in_replace_block = false;
                continue;
            }
            if let Some((old, target, is_local)) = parse_go_replace_line(line) {
                if is_local {
                    replace_locals.push((old, target));
                } else {
                    replace_modules.push((old, target));
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("module") {
            let rest = rest.trim();
            if !rest.is_empty() {
                module_name = Some(rest.split_whitespace().next().unwrap_or("").to_string());
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("require") {
            let rest = rest.trim();
            if rest == "(" {
                in_require_block = true;
                continue;
            }
            let mut parts = rest.split_whitespace();
            if let Some(path) = parts.next() {
                if !path.is_empty() && path != "(" {
                    requires.push(path.to_string());
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("replace") {
            let rest = rest.trim();
            if rest == "(" {
                in_replace_block = true;
                continue;
            }
            if let Some((old, target, is_local)) = parse_go_replace_line(rest) {
                if is_local {
                    replace_locals.push((old, target));
                } else {
                    replace_modules.push((old, target));
                }
            }
        }
    }
    let module_name = module_name.filter(|n| !n.is_empty())?;
    requires.sort();
    requires.dedup();
    replace_locals.sort();
    replace_locals.dedup();
    replace_modules.sort();
    replace_modules.dedup();
    Some((module_name, requires, replace_locals, replace_modules))
}

type GoWorkParse = (Vec<String>, Vec<(String, String)>, Vec<(String, String)>);

pub(crate) fn parse_go_work(text: &str) -> Option<GoWorkParse> {
    let mut uses = Vec::new();
    let mut replace_locals: Vec<(String, String)> = Vec::new();
    let mut replace_modules: Vec<(String, String)> = Vec::new();
    let mut in_use_block = false;
    let mut in_replace_block = false;
    for raw_line in text.lines() {
        let line = raw_line.split("//").next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        if in_use_block {
            if line.starts_with(')') {
                in_use_block = false;
                continue;
            }
            if let Some(p) = line.split_whitespace().next() {
                if !p.is_empty() {
                    uses.push(p.to_string());
                }
            }
            continue;
        }
        if in_replace_block {
            if line.starts_with(')') {
                in_replace_block = false;
                continue;
            }
            if let Some((old, target, is_local)) = parse_go_replace_line(line) {
                if is_local {
                    replace_locals.push((old, target));
                } else {
                    replace_modules.push((old, target));
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("use") {
            let rest = rest.trim();
            if rest == "(" {
                in_use_block = true;
                continue;
            }
            if !rest.is_empty() {
                if let Some(p) = rest.split_whitespace().next() {
                    uses.push(p.to_string());
                }
            }
            continue;
        }
        if let Some(rest) = line.strip_prefix("replace") {
            let rest = rest.trim();
            if rest == "(" {
                in_replace_block = true;
                continue;
            }
            if let Some((old, target, is_local)) = parse_go_replace_line(rest) {
                if is_local {
                    replace_locals.push((old, target));
                } else {
                    replace_modules.push((old, target));
                }
            }
        }
    }
    uses.sort();
    uses.dedup();
    replace_locals.sort();
    replace_locals.dedup();
    replace_modules.sort();
    replace_modules.dedup();
    Some((uses, replace_locals, replace_modules))
}

fn parse_go_replace_line(line: &str) -> Option<(String, String, bool)> {
    // old [v] => new [v]
    let (left, right) = line.split_once("=>")?;
    let old = left.split_whitespace().next()?.trim();
    if old.is_empty() {
        return None;
    }
    let new_path = right.split_whitespace().next()?.trim();
    if new_path.is_empty() {
        return None;
    }
    let is_local = new_path.starts_with("./")
        || new_path.starts_with("../")
        || new_path.starts_with("/")
        || new_path.starts_with("\\\\")
        || (new_path.len() >= 2 && new_path.as_bytes()[1] == b':');
    if is_local {
        Some((old.to_string(), new_path.replace('\\', "/"), true))
    } else {
        // Module-path replace: only accept domain-like module paths.
        if !new_path.contains('.') && !new_path.contains('/') {
            return None;
        }
        Some((old.to_string(), new_path.to_string(), false))
    }
}

fn normalize_go_rel_path(path: &str) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    for part in path.replace('\\', "/").split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part.to_string()),
        }
    }
    if parts.is_empty() {
        Some(".".to_string())
    } else {
        Some(parts.join("/"))
    }
}

pub(crate) fn resolve_go_replace_chain(
    old: &str,
    locals: &[(String, String)],
    module_paths: &[(String, String)],
    go_modules: &[GoModuleInfo],
) -> Option<String> {
    let mut cur = old.to_string();
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..16 {
        if !seen.insert(cur.clone()) {
            return None;
        }
        if let Some((_, local)) = locals.iter().find(|(o, _)| o == &cur) {
            return Some(local.clone());
        }
        if let Some((_, new_mod)) = module_paths.iter().find(|(o, _)| o == &cur) {
            if let Some((_, local)) = locals.iter().find(|(o, _)| o == new_mod) {
                return Some(local.clone());
            }
            if let Some(m) = go_modules.iter().find(|m| m.module_name == *new_mod) {
                return Some(m.src_root.clone());
            }
            cur = new_mod.clone();
            continue;
        }
        return None;
    }
    None
}

pub(crate) fn discover_go_modules(root: &Path) -> Vec<GoModuleInfo> {
    let mut modules = Vec::new();
    let walker = WalkDir::new(root).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_dir() {
            let name = entry.file_name().to_string_lossy();
            if is_skip_dir_name(&name) || name == "vendor" || name.starts_with('.') {
                return false;
            }
        }
        true
    });
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() {
            continue;
        }
        if entry.file_name() != "go.mod" {
            continue;
        }
        let path = entry.path();
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Some((module_name, requires, replace_locals, replace_modules)) = parse_go_mod(&text)
        else {
            continue;
        };
        let dir = path.parent().unwrap_or(root);
        let rel_root = match dir.strip_prefix(root) {
            Ok(p) => {
                let s = p.to_string_lossy().replace('\\', "/");
                if s.is_empty() {
                    ".".to_string()
                } else {
                    s
                }
            }
            Err(_) => continue,
        };
        let replace_locals = replace_locals
            .into_iter()
            .filter_map(|(old, local)| {
                let joined = if rel_root == "." {
                    local
                } else {
                    format!("{}/{}", rel_root, local)
                };
                let normalized = normalize_go_rel_path(&joined)?;
                Some((old, normalized))
            })
            .collect();
        modules.push(GoModuleInfo {
            src_root: rel_root,
            module_name,
            requires,
            require_versions: parse_go_mod_require_versions(&text),
            replace_locals,
            replace_modules,
        });
    }
    modules.sort_by(|a, b| {
        a.src_root
            .cmp(&b.src_root)
            .then_with(|| a.module_name.cmp(&b.module_name))
    });
    modules.dedup_by(|a, b| a.src_root == b.src_root && a.module_name == b.module_name);
    modules
}

pub(crate) fn discover_go_work(root: &Path) -> Vec<GoWorkInfo> {
    let mut works = Vec::new();
    let walker = WalkDir::new(root).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_dir() {
            let name = entry.file_name().to_string_lossy();
            if is_skip_dir_name(&name) || name == "vendor" || name.starts_with('.') {
                return false;
            }
        }
        true
    });
    for entry in walker {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_file() || entry.file_name() != "go.work" {
            continue;
        }
        let path = entry.path();
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        let Some((uses, replace_locals, replace_modules)) = parse_go_work(&text) else {
            continue;
        };
        let dir = path.parent().unwrap_or(root);
        let rel_root = match dir.strip_prefix(root) {
            Ok(p) => {
                let s = p.to_string_lossy().replace('\\', "/");
                if s.is_empty() {
                    ".".to_string()
                } else {
                    s
                }
            }
            Err(_) => continue,
        };
        let norm = |local: String| -> Option<String> {
            let joined = if rel_root == "." {
                local
            } else {
                format!("{}/{}", rel_root, local)
            };
            normalize_go_rel_path(&joined)
        };
        let uses = uses.into_iter().filter_map(norm).collect();
        let replace_locals = replace_locals
            .into_iter()
            .filter_map(|(o, l)| Some((o, norm(l)?)))
            .collect();
        works.push(GoWorkInfo {
            src_root: rel_root,
            uses,
            replace_locals,
            replace_modules,
        });
    }
    works.sort_by(|a, b| a.src_root.cmp(&b.src_root));
    works.dedup_by(|a, b| a.src_root == b.src_root);
    works
}
