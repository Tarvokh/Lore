use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::call_graph::{
    resolve_project_wide, CrateMap, CrateRef, CrateSource, FactLink, Resolution, ResolveFacts,
};
pub(crate) use crate::cargo_workspace::*;
use crate::error::CliError;
pub(crate) use crate::go_workspace::*;
use crate::json_units::{
    JsonBuildContext, JsonHotspot, JsonOutput, JsonProjectRoot, JsonProvenance, JsonUnit,
};
use crate::memory_store;
use lore_ir::{
    canonicalize_relative, ArchitectureGraph, ContentHash, EdgeKind, SemanticUnit, UnitId, UnitKind,
};
use lore_parser::{
    FieldType, FunctionReturn, GoParser, LocalBinding, OptionType, Parser, PatternBinding,
    ReturnBinding, RustParser, UnitScope, UnresolvedCall, UnresolvedImpl, UseDecl,
};
use walkdir::WalkDir;

/// Resolve `impl Trait for Type` pairs whose endpoints live in different
/// files. The Rust backend stays pure and per-file; this is the project-wide
/// second pass. A name shared by more than one type is ambiguous and skipped
/// rather than guessing — LORE never invents ghost edges.
fn resolve_project_wide_impls(graph: &mut ArchitectureGraph, mut unresolved: Vec<UnresolvedImpl>) {
    let mut index: HashMap<String, Option<UnitId>> = HashMap::new();
    for unit in graph.units() {
        if !matches!(
            unit.kind,
            UnitKind::Struct | UnitKind::Enum | UnitKind::Trait
        ) {
            continue;
        }
        match index.entry(unit.name.clone()) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(Some(unit.id.clone()));
            }
            std::collections::hash_map::Entry::Occupied(mut slot) => {
                if slot.get().as_ref() != Some(&unit.id) {
                    slot.insert(None); // ambiguous name
                }
            }
        }
    }

    // Deterministic order: file walk order is not part of the contract.
    unresolved.sort_by(|a, b| {
        a.type_name
            .cmp(&b.type_name)
            .then_with(|| a.trait_name.cmp(&b.trait_name))
            .then_with(|| a.impl_unit_id.as_str().cmp(b.impl_unit_id.as_str()))
    });
    for imp in unresolved {
        let (Some(Some(from)), Some(Some(to))) =
            (index.get(&imp.type_name), index.get(&imp.trait_name))
        else {
            continue;
        };
        if let Err(err) = graph.add_edge(from.clone(), to.clone(), EdgeKind::Implements) {
            eprintln!("warn: skip cross-file impl: {err}");
        }
    }
}

pub(crate) struct ScanOptions<'a> {
    pub root: Option<&'a Path>,
    pub json: bool,
    pub verbose: bool,
    pub max_hotspots: usize,
    pub out: Option<&'a Path>,
    pub all_rs: bool,
    pub memory: Option<&'a Path>,
    pub cache_dir: Option<&'a Path>,
    pub goos: Option<&'a str>,
    pub goarch: Option<&'a str>,
    pub go_tags: &'a [String],
    /// Worker threads for deterministic parallel parsing (`None` or `Some(0)` = auto).
    pub jobs: Option<usize>,
}

fn effective_jobs(requested: Option<usize>, file_count: usize) -> usize {
    if file_count <= 1 {
        return 1;
    }
    let n = match requested {
        Some(0) | None => std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(1),
        Some(v) => v,
    };
    n.max(1).min(file_count)
}

enum FileParseOutcome {
    Failed(String),
    Skipped {
        rel_path: String,
        warning: String,
    },
    Parsed {
        rel_path: String,
        parsed: Box<lore_parser::ParseResult>,
        cache_warn: Option<String>,
    },
}

fn process_file_chunk(
    chunk: &[PathBuf],
    identity_root: &Path,
    go_build: &GoBuildContext,
    cache_dir: Option<&Path>,
    cache_fingerprint: Option<&str>,
) -> Vec<FileParseOutcome> {
    let rust_parser = RustParser::new();
    let go_parser = GoParser::new();
    let mut outcomes = Vec::with_capacity(chunk.len());

    for file in chunk {
        let rel_path = match identity_path(identity_root, file) {
            Ok(rel_path) => rel_path,
            Err(err) => {
                outcomes.push(FileParseOutcome::Failed(format!(
                    "warn: skip {}: {err}",
                    file.to_string_lossy()
                )));
                continue;
            }
        };

        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                outcomes.push(FileParseOutcome::Failed(format!(
                    "warn: skip {rel_path}: {err}"
                )));
                continue;
            }
        };

        if rel_path.ends_with(".go") {
            if is_go_build_excluded(&source, go_build) {
                outcomes.push(FileParseOutcome::Skipped {
                    warning: format!("warn: skip {rel_path}: excluded by go build constraint"),
                    rel_path,
                });
                continue;
            }
            if is_go_filename_constrained(&rel_path, go_build) {
                outcomes.push(FileParseOutcome::Skipped {
                    warning: format!(
                        "warn: skip {rel_path}: excluded by go filename build constraint"
                    ),
                    rel_path,
                });
                continue;
            }
        }

        let cache_key = crate::cache::CacheKey {
            fingerprint: cache_fingerprint.unwrap_or(""),
            rel_path: &rel_path,
            source: &source,
        };
        let mut cache_warn = None;
        let parsed = if let Some(dir) = cache_dir {
            if let Some(parsed) = crate::cache::load(dir, &cache_key) {
                parsed
            } else {
                let parsed = match parse_one(&rust_parser, &go_parser, &rel_path, &source) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        outcomes.push(FileParseOutcome::Failed(format!(
                            "warn: skip {rel_path}: {err}"
                        )));
                        continue;
                    }
                };
                if let Err(err) = crate::cache::store(dir, &cache_key, &parsed) {
                    cache_warn = Some(format!("warn: cache store failed for {rel_path}: {err}"));
                }
                parsed
            }
        } else {
            match parse_one(&rust_parser, &go_parser, &rel_path, &source) {
                Ok(parsed) => parsed,
                Err(err) => {
                    outcomes.push(FileParseOutcome::Failed(format!(
                        "warn: skip {rel_path}: {err}"
                    )));
                    continue;
                }
            }
        };

        outcomes.push(FileParseOutcome::Parsed {
            rel_path,
            parsed: Box::new(parsed),
            cache_warn,
        });
    }

    outcomes
}

fn parse_files_deterministic(
    files: &[PathBuf],
    identity_root: &Path,
    go_build: &GoBuildContext,
    cache_dir: Option<&Path>,
    cache_fingerprint: Option<&str>,
    jobs: Option<usize>,
) -> Vec<FileParseOutcome> {
    let workers = effective_jobs(jobs, files.len());
    if workers <= 1 {
        return process_file_chunk(files, identity_root, go_build, cache_dir, cache_fingerprint);
    }

    let chunk_size = files.len().div_ceil(workers);
    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(workers);
        for chunk in files.chunks(chunk_size) {
            handles.push(s.spawn(move || {
                process_file_chunk(chunk, identity_root, go_build, cache_dir, cache_fingerprint)
            }));
        }
        let mut all = Vec::with_capacity(files.len());
        for handle in handles {
            all.extend(handle.join().expect("parser worker panicked"));
        }
        all
    })
}

pub(crate) fn run_scan(scan_path: &Path, opts: &ScanOptions<'_>) -> Result<(), CliError> {
    let ScanOptions {
        root: root_opt,
        json,
        verbose,
        max_hotspots,
        out,
        all_rs,
        memory,
        cache_dir,
        goos,
        goarch,
        go_tags,
        jobs,
    } = *opts;
    let shown = scan_path.to_string_lossy().to_string();
    let go_build = GoBuildContext::from_args(goos, goarch, go_tags);
    let meta = fs::metadata(scan_path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            CliError::PathNotFound(shown.clone())
        } else {
            CliError::Io(err)
        }
    })?;

    let (identity_root, root_display) = resolve_root(scan_path, meta.is_dir(), root_opt)?;

    // Absolute form of the identity root, used only for physical path
    // filtering (never for UnitId identity).
    let abs_identity_root = if identity_root.is_absolute() {
        identity_root.clone()
    } else {
        std::env::current_dir()
            .map(|d| d.join(&identity_root))
            .unwrap_or_else(|_| identity_root.clone())
    };

    // Always try cargo metadata when scanning a directory, regardless of
    // all_rs (which only controls file filtering, not metadata availability).
    let cargo_metadata_result = if meta.is_dir() {
        cargo_lib_bin_roots(&identity_root)
    } else {
        CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
            crate_map: CrateMap::path_only(),
        }
    };
    let cargo_metadata_available = cargo_metadata_result.available;
    let mut packages = cargo_metadata_result.packages.clone();
    let mut package_deps = cargo_metadata_result.package_deps.clone();
    let mut meta_roots = cargo_metadata_result;

    let go_modules = discover_go_modules(&identity_root);
    let go_works = discover_go_work(&identity_root);
    for module in &go_modules {
        let mod_name = module.module_name.replace('/', "::");
        meta_roots
            .crate_map
            .push_go_module(module.src_root.clone(), module.module_name.clone());
        if !packages.iter().any(|p| p == &mod_name) {
            packages.push(mod_name.clone());
        }
        for (req, version) in &module.require_versions {
            let replaced = module.replace_locals.iter().any(|(old, _)| old == req)
                || module.replace_modules.iter().any(|(old, _)| old == req)
                || go_works.iter().any(|gw| {
                    gw.replace_locals.iter().any(|(old, _)| old == req)
                        || gw.replace_modules.iter().any(|(old, _)| old == req)
                });
            if !replaced {
                meta_roots
                    .crate_map
                    .push_go_requirement(req.clone(), version.clone());
            }
        }
        for req in &module.requires {
            let edge = (mod_name.clone(), req.replace('/', "::"));
            if !package_deps.iter().any(|e| e == &edge) {
                package_deps.push(edge);
            }
        }
        for (old_mod, local_root) in &module.replace_locals {
            let replaced = old_mod.replace('/', "::");
            meta_roots
                .crate_map
                .push_go_replace_alias(local_root.clone(), old_mod.clone());
            if !packages.iter().any(|p| p == &replaced) {
                packages.push(replaced.clone());
            }
            let edge = (mod_name.clone(), replaced.clone());
            if !package_deps.iter().any(|e| e == &edge) {
                package_deps.push(edge);
            }
        }
        for (old_mod, new_mod) in &module.replace_modules {
            let new_mod_norm = new_mod.replace('/', "::");
            if let Some(src_root) = resolve_go_replace_chain(
                old_mod,
                &module.replace_locals,
                &module.replace_modules,
                &go_modules,
            ) {
                let replaced = old_mod.replace('/', "::");
                meta_roots
                    .crate_map
                    .push_go_replace_alias(src_root, old_mod.clone());
                if !packages.iter().any(|p| p == &replaced) {
                    packages.push(replaced.clone());
                }
                let edge = (mod_name.clone(), replaced.clone());
                if !package_deps.iter().any(|e| e == &edge) {
                    package_deps.push(edge);
                }
                let edge_new = (mod_name.clone(), new_mod_norm.clone());
                if !package_deps.iter().any(|e| e == &edge_new) {
                    package_deps.push(edge_new);
                }
            }
        }
    }
    for gw in &go_works {
        for (old_mod, local_root) in &gw.replace_locals {
            meta_roots
                .crate_map
                .push_go_replace_alias(local_root.clone(), old_mod.clone());
        }
        for (old_mod, _new_mod) in &gw.replace_modules {
            if let Some(src_root) = resolve_go_replace_chain(
                old_mod,
                &gw.replace_locals,
                &gw.replace_modules,
                &go_modules,
            ) {
                meta_roots
                    .crate_map
                    .push_go_replace_alias(src_root, old_mod.clone());
            }
        }
    }
    packages.sort();
    packages.dedup();
    package_deps.sort();
    package_deps.dedup();

    let candidates: Vec<PathBuf> = if meta.is_dir() {
        collect_source_files(scan_path)
    } else {
        vec![scan_path.to_path_buf()]
    };

    // candidates_considered = walked .rs files after skipping target/ and .git/ directories, before file_allowed filter.
    let candidates_considered = candidates.len();

    let mut skipped_files: Vec<String> = Vec::new();
    let mut files: Vec<PathBuf> = Vec::new();

    for file in &candidates {
        let abs_file = if file.is_absolute() {
            file.clone()
        } else {
            std::env::current_dir()
                .map(|d| d.join(file))
                .unwrap_or_else(|_| file.clone())
        };
        let rel = identity_path(&identity_root, file.as_path())
            .unwrap_or_else(|_| file.to_string_lossy().to_string());
        if file_allowed(&rel, &abs_file, &abs_identity_root, all_rs, &meta_roots) {
            files.push(file.clone());
        } else {
            skipped_files.push(rel);
        }
    }
    skipped_files.sort();
    let mut files_skipped = skipped_files.len();

    if files.is_empty() {
        eprintln!("warn: no .rs or .go files found in the specified path");
    }

    let constitution_digest = {
        let cfg_path = crate::rules::discover_lore_toml_from(&identity_root);
        let cfg_text = match &cfg_path {
            Some(p) => fs::read_to_string(p).map_err(CliError::Io)?,
            None => String::new(),
        };
        ContentHash::from_content(&cfg_text).as_str().to_string()
    };
    let cache_fingerprint = cache_dir.map(|_| {
        ContentHash::from_content(&format!(
            "cache_schema={}\nlore={}\nparser={}\ncode={}\nall_rs={}\nconstitution={}\nscan_flags=max_hotspots,json,out,memory,cache\n",
            crate::cache::CACHE_SCHEMA_VERSION,
            env!("CARGO_PKG_VERSION"),
            lore_parser::VERSION,
            crate::cache::code_fingerprint(),
            all_rs,
            constitution_digest
        ))
        .as_str()
        .to_string()
    });

    let mut graph = ArchitectureGraph::new();
    let mut files_seen: usize = 0;
    let mut files_failed: usize = 0;
    let mut files_partial: usize = 0;
    let mut reasons_total: usize = 0;
    let mut partial_files: Vec<String> = Vec::new();
    let mut unsafe_items: u32 = 0;
    let mut unresolved_impls: Vec<UnresolvedImpl> = Vec::new();
    let mut unresolved_calls: Vec<UnresolvedCall> = Vec::new();
    let mut unit_scopes: Vec<UnitScope> = Vec::new();
    let mut use_decls: HashMap<String, Vec<UseDecl>> = HashMap::new();
    let mut go_package_names: HashMap<String, String> = HashMap::new();
    let mut local_use_decls: Vec<(UnitId, UseDecl, Option<lore_parser::SourceScope>)> = Vec::new();
    let mut local_bindings: Vec<LocalBinding> = Vec::new();
    let mut field_types: Vec<FieldType> = Vec::new();
    let mut function_returns: Vec<FunctionReturn> = Vec::new();
    let mut return_bindings: Vec<ReturnBinding> = Vec::new();
    let mut option_types: Vec<OptionType> = Vec::new();
    let mut pattern_bindings: Vec<PatternBinding> = Vec::new();
    let mut name_facts: HashMap<String, lore_parser::NameFacts> = HashMap::new();
    let mut references: Vec<lore_parser::PathReference> = Vec::new();
    let mut go_interfaces: HashMap<String, Vec<lore_parser::GoInterface>> = HashMap::new();
    let mut go_dot_imports: HashMap<String, Vec<String>> = HashMap::new();
    let mut field_files: Vec<String> = Vec::new();

    let outcomes = parse_files_deterministic(
        &files,
        &identity_root,
        &go_build,
        cache_dir,
        cache_fingerprint.as_deref(),
        jobs,
    );

    for outcome in outcomes {
        files_seen += 1;
        let (rel_path, parsed) = match outcome {
            FileParseOutcome::Failed(warning) => {
                eprintln!("{warning}");
                files_failed += 1;
                continue;
            }
            FileParseOutcome::Skipped { rel_path, warning } => {
                eprintln!("{warning}");
                files_skipped += 1;
                skipped_files.push(rel_path);
                continue;
            }
            FileParseOutcome::Parsed {
                rel_path,
                parsed,
                cache_warn,
            } => {
                if let Some(warning) = cache_warn {
                    eprintln!("{warning}");
                }
                (rel_path, *parsed)
            }
        };
        if parsed.partial {
            files_partial += 1;
            partial_files.push(rel_path.clone());
        }

        for unit in parsed.units {
            reasons_total += unit.reasons.len();
            graph.add_unit(unit);
        }
        let is_rust_file = rel_path.ends_with(".rs");
        for edge in parsed.edges {
            // Rust `Implements` edges are proven project-wide by name binding
            // (see `call_graph::binder`); the per-file name match is not used.
            if is_rust_file && edge.kind == EdgeKind::Implements {
                continue;
            }
            match graph.add_edge(edge.from.clone(), edge.to.clone(), edge.kind) {
                Ok(_) => {}
                Err(err) => eprintln!("warn: skip {rel_path}: {err}"),
            }
        }
        unsafe_items += parsed.unsafe_count;
        if !is_rust_file {
            unresolved_impls.extend(parsed.unresolved_impls);
        }
        name_facts.insert(rel_path.clone(), parsed.name_facts);
        references.extend(parsed.reach_facts.references);
        if !parsed.reach_facts.go_interfaces.is_empty() {
            go_interfaces.insert(rel_path.clone(), parsed.reach_facts.go_interfaces);
        }
        if !parsed.reach_facts.go_dot_imports.is_empty() {
            go_dot_imports.insert(rel_path.clone(), parsed.reach_facts.go_dot_imports);
        }
        field_files.extend(std::iter::repeat_n(
            rel_path.clone(),
            parsed.field_types.len(),
        ));
        unresolved_calls.extend(parsed.unresolved_calls);
        unit_scopes.extend(parsed.unit_scopes);
        if let Some(pkg) = parsed.go_package_name {
            go_package_names.insert(rel_path.clone(), pkg);
        }
        use_decls.insert(rel_path.clone(), parsed.use_decls);
        local_use_decls.extend(parsed.local_use_decls);
        local_bindings.extend(parsed.local_bindings);
        field_types.extend(parsed.field_types);
        function_returns.extend(parsed.function_returns);
        return_bindings.extend(parsed.return_bindings);
        option_types.extend(parsed.option_types);
        pattern_bindings.extend(parsed.pattern_bindings);
    }

    // Correct Go default import aliases using proven package declarations.
    {
        let mut import_pkg: HashMap<String, String> = HashMap::new();
        let mut conflict: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for (file, pkg_name) in &go_package_names {
            let Some(module) = meta_roots.crate_map.crate_of_file(file) else {
                continue;
            };
            let segs =
                crate::call_graph::identity::file_module_segments(file, &meta_roots.crate_map);
            let module_path = module.replace("::", "/");
            let import_path = if segs.is_empty() {
                module_path
            } else {
                format!("{}/{}", module_path, segs.join("/"))
            };
            match import_pkg.get(&import_path) {
                None => {
                    import_pkg.insert(import_path, pkg_name.clone());
                }
                Some(prev) if prev == pkg_name => {}
                Some(_) => {
                    conflict.insert(import_path);
                }
            }
        }
        for c in &conflict {
            import_pkg.remove(c);
        }
        for (file, decls) in use_decls.iter_mut() {
            if !file.ends_with(".go") {
                continue;
            }
            for decl in decls.iter_mut() {
                if decl.is_glob {
                    continue;
                }
                let import_path = decl.path.join("/");
                if let Some(real_pkg) = import_pkg.get(&import_path) {
                    let last = decl.path.last().map(String::as_str).unwrap_or("");
                    if decl.alias == last && decl.alias != *real_pkg {
                        decl.alias = real_pkg.clone();
                    }
                }
            }
        }
    }

    // Calls read from std macro arguments stand only while the macro name is
    // the std one: a workspace `macro_rules!` of that name may expand to
    // anything.
    {
        let defined: std::collections::HashSet<&str> = name_facts
            .values()
            .flat_map(|facts| facts.macro_rules.iter().map(String::as_str))
            .collect();
        let dropped: std::collections::HashSet<(lore_ir::UnitId, usize)> = name_facts
            .values()
            .flat_map(|facts| facts.std_macro_calls.iter())
            .filter(|(_, _, names)| names.iter().any(|n| defined.contains(n.as_str())))
            .map(|(caller, start, _)| (caller.clone(), *start))
            .collect();
        if !dropped.is_empty() {
            unresolved_calls.retain(|call| {
                call.source_span
                    .is_none_or(|(s, _)| !dropped.contains(&(call.caller_id.clone(), s)))
            });
        }
    }
    // Second pass: resolve impls whose type/trait live in another file,
    // then call expressions with scope/alias context from the whole tree.
    resolve_project_wide_impls(&mut graph, unresolved_impls);
    let use_decls_for_pipes = use_decls.clone();
    let mut local_uses_for_pipes: HashMap<String, Vec<lore_parser::UseDecl>> = HashMap::new();
    for (uid, decl, _) in &local_use_decls {
        local_uses_for_pipes
            .entry(uid.as_str().to_string())
            .or_default()
            .push(decl.clone());
    }
    let crate::call_graph::ResolveOutput {
        evidence: call_evidence,
        reach_edges,
        unresolved_references,
    } = resolve_project_wide(
        &mut graph,
        unresolved_calls,
        ResolveFacts {
            unit_scopes,
            use_decls,
            local_use_decls,
            local_bindings,
            field_types,
            function_returns,
            return_bindings,
            option_types,
            pattern_bindings,
            name_facts,
            field_files,
            references,
            go_interfaces,
        },
        &meta_roots.crate_map,
        &go_package_names,
    );
    let unit_files_map: HashMap<String, String> = graph
        .units()
        .map(|u| (u.id.as_str().to_string(), u.file_path.clone()))
        .collect();
    let external_calls = crate::pipes::extract_external_calls(
        &call_evidence,
        &use_decls_for_pipes,
        &local_uses_for_pipes,
        &unit_files_map,
        &packages,
        &packages,
    );
    let mut external_calls = crate::pipes::extend_with_references(
        external_calls,
        &unresolved_references,
        &use_decls_for_pipes,
        &local_uses_for_pipes,
        &unit_files_map,
        &packages,
    );
    // Go dot-import: `import . "os/exec"` puts the package's exported names
    // in file scope. A bare call to an exported name that the workspace
    // package does not declare, in a file with exactly one dot-import, is a
    // call into that import. With several dot-imports the source does not
    // say which one supplies the name, so nothing is recorded.
    {
        let go_roots: Vec<String> = packages.iter().map(|m| m.replace("::", "/")).collect();
        for ev in &call_evidence {
            if ev.edge_added
                || ev.is_field_call
                || !ev.qualifiers.is_empty()
                || !ev.candidates.is_empty()
            {
                continue;
            }
            if !ev.callee.chars().next().is_some_and(|c| c.is_uppercase()) {
                continue;
            }
            let Some([import]) = unit_files_map
                .get(&ev.from)
                .and_then(|file| go_dot_imports.get(file))
                .map(Vec::as_slice)
            else {
                continue;
            };
            if go_roots
                .iter()
                .any(|m| import == m || import.starts_with(&format!("{m}/")))
            {
                continue;
            }
            external_calls.push(crate::pipes::ExternalCall {
                from: ev.from.clone(),
                library: import.clone(),
                symbol: ev.callee.clone(),
                via: "dot_import".to_string(),
            });
        }
        external_calls.sort();
        external_calls.dedup();
    }

    let contains_edges = graph
        .edges()
        .iter()
        .filter(|e| e.kind == lore_ir::EdgeKind::Contains)
        .count();
    let implements_edges = graph
        .edges()
        .iter()
        .filter(|e| e.kind == lore_ir::EdgeKind::Implements)
        .count();
    let calls_edges = graph
        .edges()
        .iter()
        .filter(|e| e.kind == lore_ir::EdgeKind::Calls)
        .count();
    let total_edges = graph.edge_count();
    let other_edges = total_edges - contains_edges - implements_edges - calls_edges;

    partial_files.sort();

    let hotspot_units = select_hotspots(&graph, max_hotspots, |u| {
        !is_test_noise(u.kind, &u.name, &u.file_path)
    });

    // Memory-only scans still need the digest path, even without --json/--out.
    if json || out.is_some() || memory.is_some() {
        let hotspots_json: Vec<JsonHotspot> = hotspot_units
            .iter()
            .enumerate()
            .map(|(idx, unit)| {
                // Written annotation: the closure tuple binding has no type
                // fact of its own, so anchor it in source text instead.
                let unit: &SemanticUnit = unit;
                let score = graph.hotness(&unit.id).unwrap_or(0.0);
                let hotness = ((score as f64) * 100.0).round() / 100.0;
                let why = unit
                    .primary_reason()
                    .map(|r| oneline_why(&r.text))
                    .unwrap_or_else(|| "(no reason yet)".to_string());
                JsonHotspot {
                    rank: idx + 1,
                    name: unit.name.clone(),
                    kind: unit.kind.to_string(),
                    file_path: unit.file_path.clone(),
                    hotness,
                    why,
                }
            })
            .collect();
        let mut units_list: Vec<JsonUnit> = graph
            .units()
            .map(|u| JsonUnit {
                id: u.id.as_str().to_string(),
                kind: u.kind.to_string(),
                name: u.name.clone(),
                file_path: u.file_path.clone(),
                content_hash: u.content_hash.as_str().to_string(),
                frontend: Some(if u.file_path.ends_with(".go") {
                    "go".to_string()
                } else {
                    "rust".to_string()
                }),
                root_path: meta_roots.crate_map.src_root_of_file(&u.file_path),
            })
            .collect();
        units_list.sort_by(|a, b| a.id.cmp(&b.id));

        let graph_hash = graph.graph_hash();
        if let Some(memory_dir) = memory {
            memory_store::append_from_scan(
                memory_dir,
                &units_list,
                graph_hash.as_str(),
                total_edges,
                &packages,
                &package_deps,
            )?;
        }

        // Provenance counts describe inserted edges only. They are informational
        // in JSON; scripts/lore-gate.sh is where the policy is enforced.
        let evidence_edges = call_evidence.iter().filter(|e| e.edge_added);
        let provenance = JsonProvenance {
            edges_without_basis: call_evidence
                .iter()
                .filter(|e| {
                    e.edge_added
                        && e.resolution != Resolution::Exact
                        && e.resolution != Resolution::Heuristic
                        && e.fact_link == FactLink::None
                })
                .count(),
            heuristic_edges: call_evidence
                .iter()
                .filter(|e| e.edge_added && e.resolution == Resolution::Heuristic)
                .count(),
            fact_link_literal: evidence_edges
                .clone()
                .filter(|e| e.fact_link == FactLink::Literal)
                .count(),
            fact_link_derived_literal: evidence_edges
                .clone()
                .filter(|e| e.fact_link == FactLink::DerivedLiteral)
                .count(),
            fact_link_unique_name: evidence_edges
                .clone()
                .filter(|e| e.fact_link == FactLink::UniqueName)
                .count(),
            fact_link_none: evidence_edges
                .filter(|e| e.fact_link == FactLink::None)
                .count(),
        };

        let mut project_roots: Vec<JsonProjectRoot> = meta_roots
            .crate_map
            .refs()
            .iter()
            .map(|r: &CrateRef| {
                let (kind, source) = match r.source {
                    CrateSource::CargoMetadata => ("cargo", "cargo_metadata"),
                    CrateSource::GoMod => ("go_mod", "go_mod"),
                    CrateSource::PathFallback => ("cargo", "path_fallback"),
                };
                JsonProjectRoot {
                    kind: kind.to_string(),
                    path: r.src_root.clone(),
                    name: r.name.clone(),
                    source: source.to_string(),
                }
            })
            .collect();
        for gw in &go_works {
            project_roots.push(JsonProjectRoot {
                kind: "go_work".to_string(),
                path: gw.src_root.clone(),
                name: "go.work".to_string(),
                source: "go_work".to_string(),
            });
        }
        project_roots.sort_by(|a, b| {
            a.kind
                .cmp(&b.kind)
                .then_with(|| a.path.cmp(&b.path))
                .then_with(|| a.name.cmp(&b.name))
        });
        project_roots.dedup_by(|a, b| a.kind == b.kind && a.path == b.path && a.name == b.name);

        let mut frontends: Vec<String> = units_list
            .iter()
            .filter_map(|u| u.frontend.clone())
            .collect();
        frontends.sort();
        frontends.dedup();
        let json_output = JsonOutput {
            schema_version: 1,
            path: shown.clone(),
            root: root_display.clone(),
            files: files_seen,
            files_failed,
            files_partial,
            files_skipped,
            skipped_files,

            candidates_considered,
            lore_version: env!("CARGO_PKG_VERSION").to_string(),
            lore_parser_version: lore_parser::VERSION.to_string(),
            all_rs,
            cargo_metadata_available,
            project_roots,
            frontends,
            build_context: JsonBuildContext {
                goos: go_build.goos.clone(),
                goarch: go_build.goarch.clone(),
                go_tags: go_build.tags.iter().cloned().collect(),
            },
            packages: packages.clone(),
            package_dependency_edges: package_deps
                .iter()
                .map(|(f, t)| serde_json::json!({"from": f, "to": t}))
                .collect(),
            package_dependency_edge_count: package_deps.len(),
            unit_count: graph.unit_count(),
            edges: total_edges,
            graph_hash: graph_hash.as_str().to_string(),
            architecture_hash: memory_store::state_hash(
                graph_hash.as_str(),
                &packages,
                &package_deps,
            )
            .as_str()
            .to_string(),
            reasons: reasons_total,
            hotspots: hotspots_json,
            partial_files: partial_files.clone(),
            unsafe_items,
            contains_edges,
            implements_edges,
            calls_edges,
            other_edges,
            call_evidence,
            external_calls,
            reach_edges,
            provenance,
            units: units_list,
            constitution_digest: constitution_digest.clone(),
            constitution_version: 1,
        };
        let json_str = serde_json::to_string(&json_output)
            .map_err(|e| CliError::Json(shown.clone(), e.to_string()))?;
        if let Some(out_path) = out {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(CliError::Io)?;
            }
            fs::write(out_path, json_str).map_err(CliError::Io)?;
        } else if json {
            println!("{}", json_str);
        }
        if json {
            return Ok(());
        }
    }

    for p in &partial_files {
        eprintln!("warn: partial parse: {p}");
    }

    if !verbose {
        // Quiet single-line summary.
        println!(
            "lore scan root={} files={} units={} packages={} -> {}",
            root_display,
            files_seen,
            graph.unit_count(),
            packages.len(),
            out.map(|p| p.to_string_lossy().to_string())
                .unwrap_or_else(|| "(stdout)".to_string())
        );
        return Ok(());
    }

    println!("LORE scan");
    println!("path: {shown}");
    println!("root: {root_display}");
    println!("files: {files_seen}");
    println!("files_failed: {files_failed}");
    println!("files_partial: {files_partial}");
    println!("files_skipped: {files_skipped}");
    println!("lore_version: {}", env!("CARGO_PKG_VERSION"));
    println!("lore_parser_version: {}", lore_parser::VERSION);
    println!("all_rs: {all_rs}");
    println!("cargo_metadata_available: {cargo_metadata_available}");
    println!("packages: {}", packages.len());
    println!("package_dependency_edges: {}", package_deps.len());
    if package_deps.len() <= 20 {
        for (f, t) in &package_deps {
            println!("  {} -> {}", f, t);
        }
    }
    println!("units: {}", graph.unit_count());
    println!("edges: {}", total_edges);
    println!("reasons: {reasons_total}");
    println!("unsafe_items: {unsafe_items}");
    println!("contains_edges: {contains_edges}");
    println!("implements_edges: {implements_edges}");
    println!("calls_edges: {calls_edges}");
    println!("other_edges: {other_edges}");

    if graph.unit_count() == 0 {
        println!("No semantic units found.");
        return Ok(());
    }
    if max_hotspots == 0 {
        return Ok(());
    }
    println!();
    println!("hotspots:");
    if hotspot_units.is_empty() {
        println!("  (none)");
    } else {
        for (index, unit) in hotspot_units.iter().enumerate() {
            // Same written anchor as the JSON path above, for the text report.
            let unit: &SemanticUnit = unit;
            let score = graph.hotness(&unit.id).unwrap_or(0.0);
            let why = unit
                .primary_reason()
                .map(|reason| oneline_why(&reason.text))
                .unwrap_or_else(|| "(no reason yet)".to_string());
            println!(
                "  {}. {} {} ({}) hotness={score:.2}",
                index + 1,
                unit.kind,
                unit.name,
                unit.file_path
            );
            println!("     why: {why}");
        }
    }
    Ok(())
}

pub(crate) fn collect_source_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let walker = WalkDir::new(dir).into_iter().filter_entry(|entry| {
        if entry.depth() == 0 {
            return true;
        }
        if entry.file_type().is_dir() {
            let name = entry.file_name().to_string_lossy();
            if is_skip_dir_name(&name) || name.starts_with('.') {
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
        let is_go = entry.path().extension().is_some_and(|ext| ext == "go");
        let is_rs = entry.path().extension().is_some_and(|ext| ext == "rs");
        if !is_go && !is_rs {
            continue;
        }
        if is_go && entry.path().components().any(|c| c.as_os_str() == "vendor") {
            continue;
        }
        out.push(entry.path().to_path_buf());
    }
    out.sort();
    out
}

/// Filter noise first, then take at most `max` hotspots. The old order
/// (take `max * 4` candidates, then filter) could return fewer than `max`
/// results whenever the hottest units happened to be tests.
pub(crate) fn select_hotspots(
    graph: &ArchitectureGraph,
    max: usize,
    keep: impl Fn(&SemanticUnit) -> bool,
) -> Vec<SemanticUnit> {
    if max == 0 {
        return Vec::new();
    }
    graph
        .hotspots(graph.unit_count())
        .into_iter()
        .filter(|unit| keep(unit))
        .take(max)
        .cloned()
        .collect()
}

pub(crate) fn is_skip_dir_name(name: &str) -> bool {
    name == "target" || name == ".git"
}

pub(crate) fn is_tests_rel(rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    rel == "tests.rs"
        || rel == "test.rs"
        || rel.starts_with("tests/")
        || rel.contains("/tests/")
        || rel.ends_with("/tests.rs")
        || rel.ends_with("/test.rs")
}

pub(crate) fn is_under(prefix: &Path, file: &Path) -> bool {
    file.starts_with(prefix)
}

pub(crate) fn parse_one(
    rust: &RustParser,
    go: &GoParser,
    rel_path: &str,
    source: &str,
) -> Result<lore_parser::ParseResult, lore_parser::ParserError> {
    if rel_path.ends_with(".go") {
        go.parse(rel_path, source)
    } else {
        rust.parse(rel_path, source)
    }
}

fn file_allowed(
    rel: &str,
    file: &Path,
    root: &Path,
    all_rs: bool,
    meta: &CargoLibBinRoots,
) -> bool {
    // Only components below the identity root count. A repository that
    // happens to live under `/target/checkouts/` must not be skipped.
    let below_root = file.strip_prefix(root).unwrap_or_else(|_| Path::new(rel));
    for comp in below_root.components() {
        if let std::path::Component::Normal(name) = comp {
            if is_skip_dir_name(&name.to_string_lossy()) {
                return false;
            }
        }
    }
    if all_rs {
        return true;
    }
    if is_tests_rel(rel) {
        return false;
    }
    if meta.available {
        meta.files.iter().any(|f| file == f.as_path())
            || meta.dirs.iter().any(|d| is_under(d, file))
    } else {
        true
    }
}

/// Resolve the identity root all UnitIds are relative to.
///
/// - `--root` wins when present (used exactly as typed, never canonicalized).
/// - Otherwise walk upward from the scan path (or its parent directory when
///   PATH is a file) looking for a directory containing `.git`.
/// - Otherwise fail: without a root no stable identity is possible.
pub(crate) fn resolve_root(
    scan_path: &Path,
    scan_is_dir: bool,
    root_opt: Option<&Path>,
) -> Result<(PathBuf, String), CliError> {
    if let Some(root) = root_opt {
        let display = root.to_string_lossy().to_string();
        if display.trim().is_empty() {
            return Err(CliError::NoIdentityRoot(
                "empty --root; pass a directory such as --root .".to_string(),
            ));
        }
        return Ok((root.to_path_buf(), display));
    }

    let start: PathBuf = if scan_is_dir {
        scan_path.to_path_buf()
    } else {
        match scan_path.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
            _ => PathBuf::from("."),
        }
    };
    let mut current = start;
    for _ in 0..64 {
        if current.join(".git").is_dir() {
            if current.as_os_str().is_empty() {
                return Ok((PathBuf::from("."), ".".to_string()));
            }
            return Ok((current.clone(), current.to_string_lossy().to_string()));
        }
        match current.parent() {
            Some(parent) => current = parent.to_path_buf(),
            None => break,
        }
    }
    Err(CliError::NoIdentityRoot(format!(
        "could not find a .git directory above {}; pass --root <ROOT>",
        scan_path.to_string_lossy()
    )))
}

/// Stable identity path of `file` relative to `root` (e.g.
/// `"lore-ir/src/types.rs"`), for use as the parse path in
/// [`RustParser::parse`] and therefore inside every [`lore_ir::UnitId`].
///
/// Purely lexical: no `canonicalize`, so absolute on-disk locations and
/// resolved symlinks can never leak into an ID. Fails when the file is
/// not under the root or when `..` would escape above it.
pub(crate) fn identity_path(root: &Path, file: &Path) -> Result<String, CliError> {
    let rel = lexical_relative(root, file)?;
    canonicalize_relative(&rel).map_err(|err| CliError::InvalidPath(format!("{rel}: {err}")))
}

/// Lexical `root -> file` relativization without filesystem access.
/// Computes the string that, once passed through `canonicalize_relative`,
/// yields the stable identity. No `std::fs` is touched — the check is
/// purely on components, so symlinks and absolute on-disk paths never
/// enter the identity.
pub(crate) fn lexical_relative(root: &Path, file: &Path) -> Result<String, CliError> {
    let describe = || {
        format!(
            "file {} is not under root {}",
            file.to_string_lossy(),
            root.to_string_lossy()
        )
    };
    // Normalize separators for the lexical prefix check but do NOT resolve
    // `..` yet — that is `canonicalize_relative`'s job.
    let root_raw = root.to_string_lossy().replace('\\', "/");
    let file_raw = file.to_string_lossy().replace('\\', "/");

    // Reject absolute vs relative mismatch without touching the filesystem.
    let root_abs = root_raw.starts_with('/')
        || (root_raw.len() >= 2
            && root_raw.as_bytes()[0].is_ascii_alphabetic()
            && root_raw.as_bytes()[1] == b':');
    let file_abs = file_raw.starts_with('/')
        || (file_raw.len() >= 2
            && file_raw.as_bytes()[0].is_ascii_alphabetic()
            && file_raw.as_bytes()[1] == b':');
    if root_abs != file_abs {
        return Err(CliError::NotUnderRoot(describe()));
    }

    // Special: root "." (or "./", "" ) means "current directory" — every
    // relative file is under it, identity is the file itself.
    let root_trimmed = root_raw.trim();
    if root_trimmed == "." || root_trimmed == "./" || root_trimmed.is_empty() {
        if file_abs {
            return Err(CliError::NotUnderRoot(describe()));
        }
        // Return the file path verbatim for `canonicalize_relative` to clean.
        // Trim leading "./" so `lexical_relative(".", "./a/b")` -> "a/b".
        let mut rel = file_raw.trim().to_string();
        while let Some(s) = rel.strip_prefix("./") {
            rel = s.to_string();
        }
        if rel.trim().is_empty() || rel == "." {
            return Err(CliError::InvalidPath("empty identity".to_string()));
        }
        return Ok(rel);
    }

    // For a concrete root like "lore-ir" or "lore-ir/src", require that
    // the file path starts with the root as a path prefix (component
    // boundary). Do this lexically on the raw strings, not on resolved
    // stacks, so `..` handling stays in one place.
    let root_norm = {
        let mut r = root_raw.clone();
        // Remove trailing slashes for the prefix test.
        while r.ends_with('/') && r.len() > 1 {
            r.pop();
        }
        // Also strip a single leading "./" for the comparison.
        if let Some(s) = r.strip_prefix("./") {
            s.to_string()
        } else {
            r
        }
    };
    if file_raw == root_norm {
        return Ok(file_raw);
    }
    let prefix = format!("{root_norm}/");
    if let Some(rest) = file_raw.strip_prefix(&prefix) {
        if rest.is_empty() {
            return Ok(file_raw);
        }
        return Ok(rest.to_string());
    }
    // File is not lexically under root as typed. As a fallback, try the
    // component-resolved check to give a better error for `..` escapes that
    // would otherwise look like "not under root" — keep the original error
    // kind but let `canonicalize_relative` decide escape vs not-under.
    // For now, report not-under.
    Err(CliError::NotUnderRoot(describe()))
}

pub(crate) fn is_test_noise(kind: UnitKind, name: &str, file_path: &str) -> bool {
    if kind == UnitKind::Module && (name == "tests" || name == "test") {
        return true;
    }
    if file_path.contains("/tests/") || file_path.starts_with("tests/") {
        return true;
    }
    if file_path == "tests.rs"
        || file_path == "test.rs"
        || file_path.ends_with("/tests.rs")
        || file_path.ends_with("/test.rs")
    {
        return true;
    }
    false
}

/// Collapse a reason to one display line: all whitespace runs become a
/// single space, then truncate by Unicode scalar values to 120 chars max
/// (117 + `"..."`). Never slices bytes, so multi-byte chars stay intact.
pub(crate) fn oneline_why(text: &str) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let flat = flat.trim();
    if flat.chars().count() <= 120 {
        flat.to_string()
    } else {
        let truncated: String = flat.chars().take(117).collect();
        format!("{truncated}...")
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests_suite;
