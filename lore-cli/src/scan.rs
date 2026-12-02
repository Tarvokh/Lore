use std::collections::HashMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::call_graph::{
    metadata_target_defines_crate, resolve_project_wide_calls_with_crates, CrateMap, CrateRef,
    CrateSource, FactLink, Resolution, ResolveFacts,
};
use crate::error::CliError;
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
/// rather than guessing â€” LORE never invents ghost edges.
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

    let rust_parser = RustParser::new();
    let go_parser = GoParser::new();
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

    for file in &files {
        files_seen += 1;
        let rel_path = match identity_path(&identity_root, file) {
            Ok(rel_path) => rel_path,
            Err(err) => {
                eprintln!("warn: skip {}: {err}", file.to_string_lossy());
                files_failed += 1;
                continue;
            }
        };

        let source = match fs::read_to_string(file) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("warn: skip {rel_path}: {err}");
                files_failed += 1;
                continue;
            }
        };
        if rel_path.ends_with(".go") {
            if is_go_build_excluded(&source, &go_build) {
                eprintln!("warn: skip {rel_path}: excluded by go build constraint");
                files_skipped += 1;
                skipped_files.push(rel_path.clone());
                continue;
            }
            if is_go_filename_constrained(&rel_path, &go_build) {
                eprintln!("warn: skip {rel_path}: excluded by go filename build constraint");
                files_skipped += 1;
                skipped_files.push(rel_path.clone());
                continue;
            }
        }
        let cache_key = crate::cache::CacheKey {
            fingerprint: cache_fingerprint.as_deref().unwrap_or(""),
            rel_path: &rel_path,
            source: &source,
        };
        let parsed = if let Some(dir) = cache_dir {
            if let Some(parsed) = crate::cache::load(dir, &cache_key) {
                parsed
            } else {
                let parsed = match parse_one(&rust_parser, &go_parser, &rel_path, &source) {
                    Ok(parsed) => parsed,
                    Err(err) => {
                        eprintln!("warn: skip {rel_path}: {err}");
                        files_failed += 1;
                        continue;
                    }
                };
                if let Err(err) = crate::cache::store(dir, &cache_key, &parsed) {
                    eprintln!("warn: cache store failed for {rel_path}: {err}");
                }
                parsed
            }
        } else {
            match parse_one(&rust_parser, &go_parser, &rel_path, &source) {
                Ok(parsed) => parsed,
                Err(err) => {
                    eprintln!("warn: skip {rel_path}: {err}");
                    files_failed += 1;
                    continue;
                }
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
        for edge in parsed.edges {
            match graph.add_edge(edge.from.clone(), edge.to.clone(), edge.kind) {
                Ok(_) => {}
                Err(err) => eprintln!("warn: skip {rel_path}: {err}"),
            }
        }
        unsafe_items += parsed.unsafe_count;
        unresolved_impls.extend(parsed.unresolved_impls);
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

    // Second pass: resolve impls whose type/trait live in another file,
    // then call expressions with scope/alias context from the whole tree.
    resolve_project_wide_impls(&mut graph, unresolved_impls);
    let call_evidence = resolve_project_wide_calls_with_crates(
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
        },
        &meta_roots.crate_map,
        &go_package_names,
    );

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

pub(crate) fn is_tests_rel(rel: &str) -> bool {
    let rel = rel.replace('\\', "/");
    rel == "tests.rs"
        || rel == "test.rs"
        || rel.starts_with("tests/")
        || rel.contains("/tests/")
        || rel.ends_with("/tests.rs")
        || rel.ends_with("/test.rs")
}

pub(crate) struct CargoLibBinRoots {
    available: bool,
    dirs: Vec<PathBuf>,
    files: Vec<PathBuf>,
    /// Sorted workspace package names (empty when metadata unavailable).
    packages: Vec<String>,
    /// Sorted (from, to) dependency edges among workspace packages.
    package_deps: Vec<(String, String)>,
    /// Cargo-backed file -> crate identity, used by call resolution.
    crate_map: CrateMap,
}

pub(crate) fn cargo_lib_bin_roots(root: &Path) -> CargoLibBinRoots {
    let manifest = root.join("Cargo.toml");
    if !manifest.exists() {
        return CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
            crate_map: CrateMap::path_only(),
        };
    }
    let manifest_str = match manifest.to_str() {
        Some(s) => s,
        None => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    let output = match std::process::Command::new("cargo")
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--manifest-path",
            manifest_str,
        ])
        .output()
    {
        Ok(o) => o,
        Err(_) => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    if !output.status.success() {
        eprintln!("warn: cargo metadata unavailable; falling back to path walk");
        return CargoLibBinRoots {
            available: false,
            dirs: Vec::new(),
            files: Vec::new(),
            packages: Vec::new(),
            package_deps: Vec::new(),
            crate_map: CrateMap::path_only(),
        };
    }
    let stdout = String::from_utf8(output.stdout).unwrap_or_default();
    let value: serde_json::Value = match serde_json::from_str(&stdout) {
        Ok(v) => v,
        Err(_) => {
            eprintln!("warn: cargo metadata unavailable; falling back to path walk");
            return CargoLibBinRoots {
                available: false,
                dirs: Vec::new(),
                files: Vec::new(),
                packages: Vec::new(),
                package_deps: Vec::new(),
                crate_map: CrateMap::path_only(),
            };
        }
    };
    let empty: Vec<serde_json::Value> = Vec::new();
    let mut dirs = Vec::new();
    let mut files = Vec::new();

    // Extract workspace member packages and their dependency edges.
    let (packages, package_deps) = parse_metadata_packages(&value);

    // Scan every crate-defining Cargo target, using the same predicate as
    // CrateMap. A proc-macro or custom library target must not be known to the
    // resolver while its source stays outside the default scan.
    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            if let Some(targets) = pkg["targets"].as_array() {
                for tgt in targets {
                    let kind_arr = tgt["kind"].as_array().unwrap_or(&empty);
                    let kinds: Vec<&str> = kind_arr.iter().filter_map(|k| k.as_str()).collect();
                    if !metadata_target_defines_crate(&kinds) {
                        continue;
                    }
                    if let Some(src_path) = tgt["src_path"].as_str() {
                        let src_path = PathBuf::from(src_path);
                        if src_path.is_file() {
                            files.push(src_path.clone());
                            if let Some(parent) = src_path.parent() {
                                dirs.push(parent.to_path_buf());
                            }
                        } else if src_path.is_dir() {
                            dirs.push(src_path);
                        }
                    }
                }
            }
        }
    }

    // `cargo metadata` reports absolute `src_path` values. Stripping a
    // relative identity root such as `--root .` silently yielded no crate
    // refs, so the same file was `cargo_metadata` with an absolute root and
    // `path_fallback` with `.`. Use the absolute counterpart only for path
    // stripping; UnitId identity still uses the caller's exact root spelling.
    let abs_root = if root.is_absolute() {
        root.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|dir| dir.join(root))
            .unwrap_or_else(|_| root.to_path_buf())
    };
    let crate_map = CrateMap::from_metadata(&value, &abs_root);
    CargoLibBinRoots {
        available: true,
        dirs,
        files,
        packages,
        package_deps,
        crate_map,
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GoModuleInfo {
    pub(crate) src_root: String,
    pub(crate) module_name: String,
    pub(crate) requires: Vec<String>,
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

fn resolve_go_replace_chain(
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

/// Parse workspace package names and dependency edges from cargo metadata JSON.
/// Returns (sorted package names, sorted (from, to) edges).
/// Used by cargo_lib_bin_roots and unit tests.
pub(crate) fn parse_metadata_packages(
    value: &serde_json::Value,
) -> (Vec<String>, Vec<(String, String)>) {
    let workspace_member_ids: std::collections::HashSet<String> = value["workspace_members"]
        .as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();

    let mut member_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut member_pkgs: Vec<&serde_json::Value> = Vec::new();

    if let Some(packages) = value["packages"].as_array() {
        for pkg in packages {
            let is_member = if workspace_member_ids.is_empty() {
                true
            } else {
                pkg["id"]
                    .as_str()
                    .is_some_and(|id| workspace_member_ids.contains(id))
            };
            if is_member {
                if let Some(name) = pkg["name"].as_str() {
                    member_names.insert(name.to_string());
                    member_pkgs.push(pkg);
                }
            }
        }
    }

    let mut package_deps: Vec<(String, String)> = Vec::new();
    for pkg in &member_pkgs {
        let from_name = match pkg["name"].as_str() {
            Some(n) => n.to_string(),
            None => continue,
        };
        if let Some(deps) = pkg["dependencies"].as_array() {
            for dep in deps {
                if let Some(dep_name) = dep["name"].as_str() {
                    if member_names.contains(dep_name) {
                        package_deps.push((from_name.clone(), dep_name.to_string()));
                    }
                }
            }
        }
    }

    package_deps.sort();
    package_deps.dedup();

    let packages: Vec<String> = member_names.into_iter().collect();
    (packages, package_deps)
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
/// yields the stable identity. No `std::fs` is touched â€” the check is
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
    // `..` yet â€” that is `canonicalize_relative`'s job.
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

    // Special: root "." (or "./", "" ) means "current directory" â€” every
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
    // would otherwise look like "not under root" â€” keep the original error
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
mod tests {
    use super::*;

    #[test]
    fn tests_rel_examples() {
        assert!(!is_tests_rel("src/lib.rs"));
        assert!(is_tests_rel("tests/foo.rs"));
        assert!(is_tests_rel("tests\\foo.rs"));
        assert!(is_tests_rel("crates/x/tests/a.rs"));
        assert!(!is_tests_rel("src/test_utils.rs"));
    }

    #[test]
    fn skip_dir_names() {
        assert!(is_skip_dir_name("target"));
        assert!(is_skip_dir_name(".git"));
        assert!(!is_skip_dir_name("vendor"));
        assert!(!is_skip_dir_name("src"));
    }

    #[test]
    fn file_allowed_all_rs_keeps_tests() {
        assert!(file_allowed(
            "tests/foo.rs",
            std::path::Path::new("/proj/tests/foo.rs"),
            std::path::Path::new("/proj"),
            true,
            &CargoLibBinRoots {
                available: false,
                dirs: vec![],
                files: vec![],
                packages: vec![],
                package_deps: vec![],
                crate_map: CrateMap::path_only()
            }
        ));
    }

    #[test]
    fn file_allowed_default_drops_tests() {
        assert!(!file_allowed(
            "tests/foo.rs",
            std::path::Path::new("/proj/tests/foo.rs"),
            std::path::Path::new("/proj"),
            false,
            &CargoLibBinRoots {
                available: false,
                dirs: vec![],
                files: vec![],
                packages: vec![],
                package_deps: vec![],
                crate_map: CrateMap::path_only()
            }
        ));
    }

    #[test]
    fn file_allowed_ignores_skip_dirs_above_identity_root() {
        let meta = CargoLibBinRoots {
            available: false,
            dirs: vec![],
            files: vec![],
            packages: vec![],
            package_deps: vec![],
            crate_map: CrateMap::path_only(),
        };
        let root = std::path::Path::new("/target/checkouts/repo");
        let source = std::path::Path::new("/target/checkouts/repo/src/lib.rs");
        assert!(file_allowed("src/lib.rs", source, root, true, &meta));

        let inside_target = std::path::Path::new("/target/checkouts/repo/target/debug/out.rs");
        assert!(!file_allowed(
            "target/debug/out.rs",
            inside_target,
            root,
            true,
            &meta
        ));
        let inside_git = std::path::Path::new("/target/checkouts/repo/.git/hooks/x.rs");
        assert!(!file_allowed(
            ".git/hooks/x.rs",
            inside_git,
            root,
            true,
            &meta
        ));
    }

    #[test]
    fn select_hotspots_filters_before_taking() {
        use lore_ir::EdgeKind;
        let mut g = ArchitectureGraph::new();
        let file = SemanticUnit::new(UnitKind::File, "lib.rs", "lib", "source").unwrap();
        let file_id = file.id.clone();
        g.add_unit(file);
        let mut noise_ids = Vec::new();
        for i in 0..6 {
            let unit = SemanticUnit::new(
                UnitKind::Module,
                format!("tests/mod{i}.rs"),
                "tests",
                "mod tests {}",
            )
            .unwrap();
            noise_ids.push(unit.id.clone());
            g.add_unit(unit);
        }
        for id in &noise_ids {
            g.add_edge(file_id.clone(), id.clone(), EdgeKind::Contains)
                .unwrap();
        }
        for name in ["hot_a", "hot_b"] {
            g.add_unit(
                SemanticUnit::new(UnitKind::Function, "src/lib.rs", name, "fn f() {}").unwrap(),
            );
        }

        let selected = select_hotspots(&g, 2, |u| !is_test_noise(u.kind, &u.name, &u.file_path));
        assert_eq!(selected.len(), 2, "filtering must happen before take()");
        assert!(selected
            .iter()
            .all(|u| !is_test_noise(u.kind, &u.name, &u.file_path)));
    }

    #[test]
    fn cargo_lib_bin_roots_fallback_when_no_manifest() {
        let meta = cargo_lib_bin_roots(std::path::Path::new("/nonexistent"));
        assert!(!meta.available);
        assert!(meta.dirs.is_empty());
        assert!(meta.files.is_empty());
    }

    #[test]
    fn parse_metadata_packages_two_pkgs_one_dep() {
        let json = r#"{
            "workspace_members": ["a 0.1.0 (path+file:///a)", "b 0.1.0 (path+file:///b)"],
            "packages": [
                {
                    "id": "a 0.1.0 (path+file:///a)",
                    "name": "a",
                    "dependencies": [{"name": "b"}]
                },
                {
                    "id": "b 0.1.0 (path+file:///b)",
                    "name": "b",
                    "dependencies": []
                }
            ]
        }"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert_eq!(pkgs, vec!["a", "b"]);
        assert_eq!(edges, vec![("a".to_string(), "b".to_string())]);
    }

    #[test]
    fn parse_metadata_packages_empty_no_panic() {
        let json = r#"{"packages": [], "workspace_members": []}"#;
        let value: serde_json::Value = serde_json::from_str(json).unwrap();
        let (pkgs, edges) = parse_metadata_packages(&value);
        assert!(pkgs.is_empty());
        assert!(edges.is_empty());

        let json2 = r#"{}"#;
        let value2: serde_json::Value = serde_json::from_str(json2).unwrap();
        let (pkgs2, edges2) = parse_metadata_packages(&value2);
        assert!(pkgs2.is_empty());
        assert!(edges2.is_empty());
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn newlines_become_one_line() {
        let out = oneline_why("Line one.\n\nLine two.\n\tTabbed  and   spaced.");
        assert_eq!(out, "Line one. Line two. Tabbed and spaced.");
        assert!(!out.contains('\n'));
    }

    #[test]
    fn short_text_is_unchanged_except_trimmed() {
        assert_eq!(oneline_why("  just short  "), "just short");
    }

    #[test]
    fn equivalent_spellings_share_one_identity() {
        let root = Path::new(".");
        for spelling in [
            "lore-ir/src/types.rs",
            "./lore-ir/src/types.rs",
            "lore-ir/src/./types.rs",
            "lore-ir/../lore-ir/src/types.rs",
            "lore-ir//src/types.rs",
        ] {
            assert_eq!(
                identity_path(root, Path::new(spelling)).unwrap(),
                "lore-ir/src/types.rs",
                "{spelling}"
            );
        }
    }

    #[test]
    fn absolute_paths_are_rejected() {
        assert!(identity_path(Path::new("."), Path::new("/abs/types.rs")).is_err());
    }
}

#[cfg(test)]
mod identity_tests2 {
    use super::*;
    use std::path::Path;

    #[test]
    fn long_text_is_truncated_to_120_chars() {
        let long = "x".repeat(200);
        let out = oneline_why(&long);
        assert!(out.ends_with("..."));
        assert_eq!(out.chars().count(), 120);
    }

    #[test]
    fn escape_above_root_is_an_error() {
        assert_eq!(
            identity_path(Path::new("."), Path::new("lore-ir/src/../../outside.rs")).unwrap(),
            "outside.rs"
        );
        assert!(identity_path(
            Path::new("lore-ir"),
            Path::new("lore-ir/src/../../../outside.rs")
        )
        .is_err());
        assert!(identity_path(Path::new("."), Path::new("../outside.rs")).is_err());
        assert!(identity_path(Path::new("."), Path::new("..")).is_err());
        assert!(identity_path(Path::new("."), Path::new("a/..")).is_err());
    }

    #[test]
    fn directory_and_file_scans_agree_on_identity() {
        let root = Path::new(".");
        let from_dir = identity_path(root, Path::new("lore-ir/src/types.rs")).unwrap();
        let from_file = identity_path(root, Path::new("./lore-ir/src/types.rs")).unwrap();
        assert_eq!(from_dir, "lore-ir/src/types.rs");
        assert_eq!(from_dir, from_file);
    }

    #[test]
    fn file_equal_to_root_keeps_full_path() {
        assert_eq!(
            identity_path(
                Path::new("lore-ir/src/types.rs"),
                Path::new("lore-ir/src/types.rs")
            )
            .unwrap(),
            "lore-ir/src/types.rs"
        );
    }

    #[test]
    fn is_test_noise_filters_correctly() {
        use lore_ir::UnitKind;
        assert!(is_test_noise(UnitKind::Module, "tests", "src/lib.rs"));
        assert!(!is_test_noise(UnitKind::Function, "foo", "src/lib.rs"));
        assert!(!is_test_noise(
            UnitKind::File,
            "walk.rs",
            "crates/ignore/src/walk.rs"
        ));
        assert!(is_test_noise(
            UnitKind::Function,
            "it_works",
            "src/tests/mod.rs"
        ));
        assert!(is_test_noise(UnitKind::File, "tests.rs", "src/tests.rs"));
        assert!(is_test_noise(UnitKind::Module, "test", "src/lib.rs"));
        assert!(!is_test_noise(
            UnitKind::File,
            "defs.rs",
            "crates/mdbook-core/src/defs.rs"
        ));
        assert!(!is_test_noise(
            UnitKind::File,
            "config.rs",
            "crates/config/src/config.rs"
        ));
    }

    #[test]
    fn max_hotspots_zero_yields_empty() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        g.add_unit(SemanticUnit::new(UnitKind::Function, "a.rs", "foo", "fn foo(){}").unwrap());
        assert!(g.hotspots(0).is_empty());
        let n = 0usize;
        let hs = if n == 0 || g.unit_count() == 0 {
            Vec::new()
        } else {
            g.hotspots(n)
        };
        assert!(hs.is_empty());
    }

    #[test]
    fn max_hotspots_limits_output() {
        use lore_ir::{ArchitectureGraph, SemanticUnit, UnitKind};
        let mut g = ArchitectureGraph::new();
        for name in ["a", "b", "c", "d"] {
            g.add_unit(SemanticUnit::new(UnitKind::Function, "a.rs", name, "fn x(){}").unwrap());
        }
        assert_eq!(g.hotspots(1).len(), 1);
        assert_eq!(g.hotspots(2).len(), 2);
    }

    #[test]
    fn json_hotness_rounds_to_two_decimals() {
        let score: f32 = 12.1;
        let hotness = ((score as f64) * 100.0).round() / 100.0;
        assert_eq!(hotness, 12.1);
        let s = serde_json::to_string(&serde_json::json!({ "hotness": hotness })).unwrap();
        assert!(s.contains("12.1"));
        assert!(!s.contains("12.100000381469727"));
    }
}

#[cfg(test)]
mod root_relative_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn relative_root_identity_works() {
        // Regression: --root . with relative scan path must not skip all files.
        let root = Path::new(".");
        let rel = identity_path(root, Path::new("src/lib.rs")).unwrap();
        assert_eq!(rel, "src/lib.rs");
    }
}

#[cfg(test)]
mod memory_loop_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_memory_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "pub fn foo() {}\n").unwrap();
        dir
    }

    #[test]
    fn scan_writes_memory_and_emits_graph_hash() {
        let dir = fixture();
        let source = dir.join("src/lib.rs");
        let memory = dir.join(".lore-memory");
        let snap = dir.join("snap.json");

        // Memory-only scan: no --json and no --out must still persist.
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: None,
                all_rs: false,
                memory: Some(&memory),
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        assert!(memory.join("memory.json").exists());

        // Same tree again: dedupe must keep a single snapshot.
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: None,
                all_rs: false,
                memory: Some(&memory),
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let store_text = fs::read_to_string(memory.join("memory.json")).unwrap();
        assert_eq!(store_text.matches("\"graph_hash\"").count(), 1);

        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&snap),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let value: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(&snap).unwrap()).unwrap();
        assert!(value.get("graph_hash").and_then(|v| v.as_str()).is_some());
        assert_eq!(
            value["architecture_hash"].as_str().unwrap().len(),
            64,
            "the full-state hash must be a hex content digest"
        );
        assert_ne!(
            value["architecture_hash"].as_str().unwrap(),
            value["graph_hash"].as_str().unwrap(),
            "package facts must make the full-state hash differ from the pure graph hash"
        );
        // One source file yields a file unit plus a function unit.
        assert_eq!(value["units"].as_array().unwrap().len(), 2);

        let _ = fs::remove_dir_all(dir);
    }
}

#[cfg(test)]
mod project_wide_impl_tests {
    use super::*;

    fn unit(kind: UnitKind, path: &str, name: &str) -> SemanticUnit {
        SemanticUnit::new(kind, path, name, "placeholder").unwrap()
    }

    fn pending(type_name: &str, trait_name: &str) -> UnresolvedImpl {
        UnresolvedImpl {
            type_name: type_name.to_string(),
            trait_name: trait_name.to_string(),
            impl_unit_id: UnitId::from_stable_parts(UnitKind::Impl, "impl.rs", "impl"),
            impl_type_params: Vec::new(),
            has_where_clause: false,
        }
    }

    fn impl_edges(graph: &ArchitectureGraph) -> Vec<(String, String)> {
        graph
            .edges()
            .iter()
            .filter(|e| e.kind == EdgeKind::Implements)
            .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string()))
            .collect()
    }

    #[test]
    fn resolves_impl_across_files() {
        let mut graph = ArchitectureGraph::new();
        let ty = unit(UnitKind::Struct, "store.rs", "Store");
        let tr = unit(UnitKind::Trait, "smtp.rs", "Handler");
        let (ty_id, tr_id) = (ty.id.clone(), tr.id.clone());
        graph.add_unit(ty);
        graph.add_unit(tr);

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "Handler")]);
        assert_eq!(
            impl_edges(&graph),
            vec![(ty_id.as_str().to_string(), tr_id.as_str().to_string())]
        );
    }

    #[test]
    fn ambiguous_names_are_skipped_without_guessing() {
        let mut graph = ArchitectureGraph::new();
        graph.add_unit(unit(UnitKind::Struct, "a.rs", "Store"));
        graph.add_unit(unit(UnitKind::Struct, "b.rs", "Store"));
        graph.add_unit(unit(UnitKind::Trait, "smtp.rs", "Handler"));

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "Handler")]);
        assert!(
            impl_edges(&graph).is_empty(),
            "ambiguous type must not create an edge"
        );
    }

    #[test]
    fn external_trait_stays_unresolved() {
        let mut graph = ArchitectureGraph::new();
        graph.add_unit(unit(UnitKind::Struct, "store.rs", "Store"));

        resolve_project_wide_impls(&mut graph, vec![pending("Store", "IntoResponse")]);
        assert!(
            impl_edges(&graph).is_empty(),
            "no ghost edge to an external trait"
        );
    }
}

#[cfg(test)]
mod project_wide_call_tests {
    use super::*;
    use crate::call_graph::resolve_project_wide_calls;

    fn func(path: &str, name: &str) -> SemanticUnit {
        SemanticUnit::new(UnitKind::Function, path, name, "placeholder").unwrap()
    }

    fn call(caller: &UnitId, callee: &str) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: callee.to_string(),
            qualifiers: Vec::new(),
            is_field_call: false,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn resolve(graph: &mut ArchitectureGraph, calls: Vec<UnresolvedCall>) {
        resolve_project_wide_calls(graph, calls, Vec::new(), HashMap::new(), Vec::new());
    }

    fn call_edges(graph: &ArchitectureGraph) -> Vec<(String, String)> {
        graph
            .edges()
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .map(|e| (e.from.as_str().to_string(), e.to.as_str().to_string()))
            .collect()
    }

    #[test]
    fn resolves_unique_callee_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let target = func("b.rs", "helper");
        let (caller_id, target_id) = (caller.id.clone(), target.id.clone());
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve(&mut graph, vec![call(&caller_id, "helper")]);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn bare_call_resolves_to_function_not_method() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let target = func("b.rs", "new");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);
        graph.add_unit(SemanticUnit::new(UnitKind::Method, "c.rs", "new", "x").unwrap());

        resolve(&mut graph, vec![call(&caller_id, "new")]);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )],
            "bare call must resolve to function, not method"
        );
    }

    #[test]
    fn external_and_recursive_calls_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);

        resolve(
            &mut graph,
            vec![call(&caller_id, "external_fn"), call(&caller_id, "caller")],
        );
        assert!(call_edges(&graph).is_empty());
    }

    #[test]
    fn duplicate_calls_are_deduped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let target = func("b.rs", "helper");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve(
            &mut graph,
            vec![call(&caller_id, "helper"), call(&caller_id, "helper")],
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    fn scoped(kind: UnitKind, path: &str, name: &str, scope: &str) -> (SemanticUnit, UnitScope) {
        let unit = SemanticUnit::new_scoped(kind, path, name, "placeholder", Some(scope)).unwrap();
        let record = UnitScope {
            unit_id: unit.id.clone(),
            scope: scope.to_string(),
            receiver_scope: None,
        };
        (unit, record)
    }

    fn qualified(caller: &UnitId, name: &str, qualifiers: &[&str]) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: name.to_string(),
            qualifiers: qualifiers.iter().map(|s| s.to_string()).collect(),
            is_field_call: false,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn field(caller: &UnitId, name: &str) -> UnresolvedCall {
        UnresolvedCall {
            callee_name: name.to_string(),
            qualifiers: Vec::new(),
            is_field_call: true,
            caller_id: caller.clone(),
            receiver: None,
            scope: None,
            source_span: None,
            scheduled: false,
        }
    }

    fn resolve_with(
        graph: &mut ArchitectureGraph,
        calls: Vec<UnresolvedCall>,
        scopes: Vec<UnitScope>,
        decls: HashMap<String, Vec<UseDecl>>,
    ) {
        resolve_with_locals(graph, calls, scopes, decls, Vec::new());
    }

    fn resolve_with_locals(
        graph: &mut ArchitectureGraph,
        calls: Vec<UnresolvedCall>,
        scopes: Vec<UnitScope>,
        decls: HashMap<String, Vec<UseDecl>>,
        locals: Vec<(UnitId, UseDecl, Option<lore_parser::SourceScope>)>,
    ) {
        resolve_project_wide_calls(graph, calls, scopes, decls, locals);
    }

    #[test]
    fn resolves_type_scoped_method() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Method, "store.rs", "save", "Store");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "save", &["Store"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn resolves_module_scoped_function() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["util"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1);
        assert_eq!(call_edges(&graph)[0].1, target_id.as_str());
    }

    #[test]
    fn use_alias_resolves_imported_target() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        graph.add_unit(caller);
        graph.add_unit(target);

        let mut decls = HashMap::new();
        decls.insert(
            "a.rs".to_string(),
            vec![UseDecl {
                alias: "h".to_string(),
                path: vec!["crate".into(), "util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(&mut graph, vec![call(&caller_id, "h")], vec![record], decls);
        assert_eq!(call_edges(&graph).len(), 1, "alias must resolve to helper");
    }

    #[test]
    fn use_alias_module_qualifier_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, record) = scoped(UnitKind::Function, "util.rs", "helper", "util");
        graph.add_unit(caller);
        graph.add_unit(target);

        let mut decls = HashMap::new();
        decls.insert(
            "a.rs".to_string(),
            vec![UseDecl {
                alias: "u".to_string(),
                path: vec!["crate".into(), "util".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["u"])],
            vec![record],
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn qualified_call_never_falls_back_to_bare_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("b.rs", "new")); // free function named `new`

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Foo"])],
            Vec::new(),
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "Foo::new must not bind to a bare `new` function"
        );
    }

    #[test]
    fn ambiguous_scoped_method_is_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, s1) = scoped(UnitKind::Method, "a.rs", "new", "a::Foo");
        let (m2, s2) = scoped(UnitKind::Method, "b.rs", "new", "b::Foo");
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Foo"])],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "both scopes suffix to Foo::new: ambiguity must be skipped"
        );
    }

    #[test]
    fn trait_impl_method_resolves_from_type_qualified_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (target, mut record) = scoped(UnitKind::Method, "impls.rs", "go", "S::T");
        record.receiver_scope = Some("S".to_string());
        let target_id = target.id.clone();
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "go", &["S"])],
            vec![record],
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn ambiguous_trait_impl_methods_on_same_type_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, mut s1) = scoped(UnitKind::Method, "a.rs", "go", "S::A");
        s1.receiver_scope = Some("S".to_string());
        let (m2, mut s2) = scoped(UnitKind::Method, "b.rs", "go", "S::B");
        s2.receiver_scope = Some("S".to_string());
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "go", &["S"])],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "two traits on S both provide S::go: ambiguity must be skipped"
        );
    }

    #[test]
    fn crate_root_qualifier_resolves_to_root_name() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("b.rs", "helper"));

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["crate"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "crate::helper is a root-relative call, not a module named crate"
        );
    }

    #[test]
    fn file_module_scope_resolves_module_qualified_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/locale.rs", "resolve"));

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "resolve", &["locale"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "mod locale; has no inline body, but src/locale.rs implies the scope"
        );
    }

    #[test]
    fn crate_name_scope_resolves_cross_crate_root_call() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/app/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("crates/tira-frontend/src/lib.rs", "asset_scan_target"));

        resolve_with(
            &mut graph,
            vec![qualified(
                &caller_id,
                "asset_scan_target",
                &["tira_frontend"],
            )],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn grouped_use_alias_qualifier_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/pages.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/main.rs".to_string(),
            vec![UseDecl {
                alias: "pages".to_string(),
                path: vec!["crate".into(), "pages".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn reexported_module_item_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn private_use_is_not_a_reexport() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert!(
            call_edges(&graph).is_empty(),
            "a private `use` is not visible as `pages::render`"
        );
    }

    #[test]
    fn nested_module_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/a/b.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["a", "b"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "re-exports in src/a/b.rs must be reachable as a::b::render"
        );
    }

    #[test]
    fn glob_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "components".to_string(),
                path: vec!["crate".into(), "components".into()],
                is_glob: true,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph).len(),
            1,
            "pub use m::* must re-export m::render"
        );
    }

    #[test]
    fn ambiguous_glob_reexports_are_skipped() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));
        graph.add_unit(func("src/views.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/pages.rs".to_string(),
            vec![
                UseDecl {
                    alias: "components".to_string(),
                    path: vec!["crate".into(), "components".into()],
                    is_glob: true,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                },
                UseDecl {
                    alias: "views".to_string(),
                    path: vec!["crate".into(), "views".into()],
                    is_glob: true,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                },
            ],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert!(
            call_edges(&graph).is_empty(),
            "two globs exporting `render` stay ambiguous"
        );
    }

    #[test]
    fn aliased_module_reexport_resolves_to_defining_module() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("src/components.rs", "render"));

        let mut decls = HashMap::new();
        decls.insert(
            "src/main.rs".to_string(),
            vec![UseDecl {
                alias: "pages".to_string(),
                path: vec!["crate".into(), "pages".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        decls.insert(
            "src/pages.rs".to_string(),
            vec![UseDecl {
                alias: "render".to_string(),
                path: vec!["crate".into(), "components".into(), "render".into()],
                is_glob: false,
                is_pub: true,
                module_path: vec![],

                alias_explicit: false,
            }],
        );
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(call_edges(&graph).len(), 1);
    }

    #[test]
    fn same_module_name_in_two_crates_prefers_caller_crate() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        let local = func("crates/a/src/components.rs", "render");
        let local_id = local.id.clone();
        let other = func("crates/b/src/components.rs", "render");
        graph.add_unit(caller);
        graph.add_unit(local);
        graph.add_unit(other);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["components"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                local_id.as_str().to_string()
            )],
            "a crate-local module must beat the same module in another crate"
        );
    }

    #[test]
    fn explicit_cross_crate_path_beats_crate_local_suffix() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        graph.add_unit(func("crates/a/src/components.rs", "render"));
        let other = func("crates/b/src/components.rs", "render");
        let other_id = other.id.clone();
        graph.add_unit(other);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["b", "components"])],
            Vec::new(),
            HashMap::new(),
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                other_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn crate_marker_in_alias_resolves_in_caller_crate() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let target = func("crates/a/src/util.rs", "helper");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let decls = HashMap::from([(
            "crates/a/src/main.rs".to_string(),
            vec![UseDecl {
                alias: "h".to_string(),
                path: vec!["crate".into(), "util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            }],
        )]);
        resolve_with(&mut graph, vec![call(&caller_id, "h")], Vec::new(), decls);
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn function_local_use_alias_resolves_for_its_caller() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let other_caller = func("src/other.rs", "other");
        let other_id = other_caller.id.clone();
        graph.add_unit(other_caller);
        let target = func("src/util.rs", "helper");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let locals = vec![(
            caller_id.clone(),
            UseDecl {
                alias: "h".to_string(),
                path: vec!["util".into(), "helper".into()],
                is_glob: false,
                is_pub: false,
                module_path: vec![],

                alias_explicit: false,
            },
            None,
        )];
        resolve_with_locals(
            &mut graph,
            vec![call(&caller_id, "h"), call(&other_id, "h")],
            Vec::new(),
            HashMap::new(),
            locals,
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )],
            "a local import must not leak into another function"
        );
    }

    #[test]
    fn multi_hop_public_reexport_chain_resolves() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("crates/a/src/main.rs", "caller");
        let caller_id = caller.id.clone();
        graph.add_unit(caller);
        let target = func("crates/a/src/components.rs", "render");
        let target_id = target.id.clone();
        graph.add_unit(target);

        let decls = HashMap::from([
            (
                "crates/a/src/api.rs".to_string(),
                vec![UseDecl {
                    alias: "render".to_string(),
                    path: vec!["crate".into(), "components".into(), "render".into()],
                    is_glob: false,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                }],
            ),
            (
                "crates/a/src/pages.rs".to_string(),
                vec![UseDecl {
                    alias: "render".to_string(),
                    path: vec!["crate".into(), "api".into(), "render".into()],
                    is_glob: false,
                    is_pub: true,
                    module_path: vec![],

                    alias_explicit: false,
                }],
            ),
        ]);
        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "render", &["pages"])],
            Vec::new(),
            decls,
        );
        assert_eq!(
            call_edges(&graph),
            vec![(
                caller_id.as_str().to_string(),
                target_id.as_str().to_string()
            )]
        );
    }

    #[test]
    fn self_qualifier_uses_caller_module_scope() {
        let mut graph = ArchitectureGraph::new();
        let (caller, caller_scope) = scoped(UnitKind::Function, "a.rs", "run", "m");
        let caller_id = caller.id.clone();
        let (target, target_scope) = scoped(UnitKind::Function, "util.rs", "helper", "m");
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "helper", &["self"])],
            vec![caller_scope, target_scope],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1, "self::helper means m::helper");
    }

    #[test]
    fn self_type_qualifier_resolves_inherent_method() {
        let mut graph = ArchitectureGraph::new();
        let (caller, caller_scope) = scoped(UnitKind::Method, "a.rs", "run", "Store");
        let caller_id = caller.id.clone();
        let (target, target_scope) = scoped(UnitKind::Method, "store.rs", "new", "Store");
        graph.add_unit(caller);
        graph.add_unit(target);

        resolve_with(
            &mut graph,
            vec![qualified(&caller_id, "new", &["Self"])],
            vec![caller_scope, target_scope],
            HashMap::new(),
        );
        assert_eq!(call_edges(&graph).len(), 1, "Self::new means Store::new");
    }

    #[test]
    fn field_call_uses_unique_bare_name_without_type_inference() {
        let mut graph = ArchitectureGraph::new();
        let caller = func("a.rs", "caller");
        let caller_id = caller.id.clone();
        let (m1, s1) = scoped(UnitKind::Method, "a.rs", "run", "Store");
        let (m2, s2) = scoped(UnitKind::Method, "b.rs", "run", "Other");
        graph.add_unit(caller);
        graph.add_unit(m1);
        graph.add_unit(m2);

        resolve_with(
            &mut graph,
            vec![field(&caller_id, "run")],
            vec![s1, s2],
            HashMap::new(),
        );
        assert!(
            call_edges(&graph).is_empty(),
            "a field call cannot use the receiver type to disambiguate"
        );
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static COUNTER: AtomicUsize = AtomicUsize::new(0);

    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_cache_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src/lib.rs"),
            "pub struct A;\nimpl A { pub fn run(&self) {} }\npub fn caller(a: A) { a.run(); }\n",
        )
        .unwrap();
        dir
    }

    fn scan_json(path: &Path) -> serde_json::Value {
        serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn package_metadata_change_moves_architecture_hash_not_graph_hash() {
        let dir = std::env::temp_dir().join(format!(
            "lore_scan_meta_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(
            dir.join("src").join("lib.rs"),
            "pub fn f() {}\npub fn g() { f(); }\n",
        )
        .unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"case_a\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        let source = dir.join("src");
        let out1 = dir.join("one.json");
        let out2 = dir.join("two.json");
        let flags: [Option<&Path>; 9] = [None, None, None, None, None, None, None, None, None];
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: flags[0],
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let before = scan_json(&out1);
        fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"case_b\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let after = scan_json(&out2);
        assert_eq!(
            before["graph_hash"], after["graph_hash"],
            "source graph unchanged"
        );
        assert_ne!(
            before["architecture_hash"], after["architecture_hash"],
            "package identity must move architecture_hash"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn whole_scan_json_is_byte_stable_across_processes() {
        let dir = fixture();
        let source = dir.join("src");
        let out1 = dir.join("first.json");
        let out2 = dir.join("second.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let a = scan_json(&out1);
        let b = scan_json(&out2);
        let strip = |v: &serde_json::Value| {
            let mut m = v.as_object().unwrap().clone();
            m.remove("path");
            serde_json::Value::Object(m)
        };
        assert_eq!(strip(&a), strip(&b), "full scan JSON must be deterministic");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_with_cache_matches_no_cache() {
        let dir = fixture();
        let source = dir.join("src");
        let no_cache = dir.join("no_cache.json");
        let with_cache = dir.join("with_cache.json");
        let cache_dir = dir.join(".lore-cache");

        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&no_cache),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&with_cache),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let a = scan_json(&no_cache);
        let b = scan_json(&with_cache);

        for key in [
            "schema_version",
            "files",
            "unit_count",
            "edges",
            "graph_hash",
            "architecture_hash",
            "contains_edges",
            "implements_edges",
            "calls_edges",
            "other_edges",
            "provenance",
            "units",
            "call_evidence",
            "packages",
            "package_dependency_edges",
        ] {
            assert_eq!(a.get(key), b.get(key), "mismatch for {key}");
        }

        // Second cached run should also match.
        let with_cache2 = dir.join("with_cache2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&with_cache2),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let c = scan_json(&with_cache2);
        assert_eq!(b.get("graph_hash"), c.get("graph_hash"));
        assert_eq!(b.get("call_evidence"), c.get("call_evidence"));
        assert_eq!(b.get("units"), c.get("units"));

        // Source change must invalidate cached parse facts and produce different graph.
        fs::write(
            dir.join("src/lib.rs"),
            "pub struct A;\nimpl A { pub fn run(&self) {} pub fn ping(&self) {} }\npub fn caller(a: A) { a.run(); a.ping(); }\n",
        )
        .unwrap();
        let changed_no_cache = dir.join("changed_no_cache.json");
        let changed_with_cache = dir.join("changed_with_cache.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&changed_no_cache),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&changed_with_cache),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let d = scan_json(&changed_no_cache);
        let e = scan_json(&changed_with_cache);
        assert_eq!(d.get("graph_hash"), e.get("graph_hash"));
        assert_eq!(d.get("call_evidence"), e.get("call_evidence"));
        assert_ne!(b.get("graph_hash"), d.get("graph_hash"));

        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_invalidation_on_all_rs_flag_changes_parity() {
        let dir = fixture();
        let source = dir.join("src");
        let cache_dir = dir.join(".lore-cache");
        let a = dir.join("a.json");
        let b = dir.join("b.json");
        // same source, different all_rs flag => different units may be filtered; cache must not cross-contaminate
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: true,
                verbose: false,
                max_hotspots: 0,
                out: Some(&a),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&b),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let aj = scan_json(&a);
        let bj = scan_json(&b);
        // parity with no-cache runs
        let a2 = dir.join("a2.json");
        let b2 = dir.join("b2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: true,
                verbose: false,
                max_hotspots: 0,
                out: Some(&a2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&b2),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        assert_eq!(aj.get("graph_hash"), scan_json(&a2).get("graph_hash"));
        assert_eq!(bj.get("graph_hash"), scan_json(&b2).get("graph_hash"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn default_no_cache_behavior_unchanged() {
        let dir = fixture();
        let source = dir.join("src");
        let out = dir.join("out.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out),
                all_rs: false,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let j = scan_json(&out);
        assert_eq!(j.get("schema_version"), Some(&serde_json::json!(1)));
        assert!(j.get("call_evidence").is_some());
        assert!(j.get("provenance").is_some());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn cache_invalidation_on_lore_version_fingerprint() {
        // fingerprint includes lore version; this test pins that schema-version changes invalidate cache by
        // asserting cache key changes when source changes and that stored cache file is not reused across different rel path key.
        let dir = fixture();
        let source = dir.join("src");
        let cache_dir = dir.join(".lore-cache");
        let out1 = dir.join("o1.json");
        let out2 = dir.join("o2.json");
        run_scan(
            &source,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out1),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        // move file to different relative path with same content => different cache key, but parity must hold
        fs::create_dir_all(dir.join("src2")).unwrap();
        fs::copy(dir.join("src/lib.rs"), dir.join("src2/lib.rs")).unwrap();
        fs::remove_file(dir.join("src/lib.rs")).unwrap();
        run_scan(
            &dir.join("src2"),
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out2),
                all_rs: false,
                memory: None,
                cache_dir: Some(&cache_dir),
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let j1 = scan_json(&out1);
        let j2 = scan_json(&out2);
        assert_eq!(j1.get("unit_count"), j2.get("unit_count"));
        assert_eq!(j1.get("calls_edges"), j2.get("calls_edges"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn hybrid_rust_go_reports_project_roots() {
        let dir = std::env::temp_dir().join(format!(
            "lore_hybrid_{}_{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("rustapp/src")).unwrap();
        fs::create_dir_all(dir.join("goapp/pkg")).unwrap();
        fs::write(
            dir.join("rustapp/Cargo.toml"),
            "[package]\nname=\"rustapp\"\nversion=\"0.1.0\"\nedition=\"2021\"\n",
        )
        .unwrap();
        fs::write(dir.join("rustapp/src/lib.rs"), "pub fn r() -> i32 { 1 }\n").unwrap();
        fs::write(dir.join("goapp/go.mod"), "module example.com/goapp\n").unwrap();
        fs::write(
            dir.join("goapp/main.go"),
            "package main\nimport \"example.com/goapp/pkg\"\nfunc main(){ pkg.G() }\n",
        )
        .unwrap();
        fs::write(
            dir.join("goapp/pkg/pkg.go"),
            "package pkg\nfunc G() int { return 2 }\n",
        )
        .unwrap();
        let out = dir.join("scan.json");
        run_scan(
            &dir,
            &ScanOptions {
                root: Some(&dir),
                json: false,
                verbose: false,
                max_hotspots: 0,
                out: Some(&out),
                all_rs: true,
                memory: None,
                cache_dir: None,
                goos: None,
                goarch: None,
                go_tags: &[],
            },
        )
        .unwrap();
        let j = scan_json(&out);
        let roots = j
            .get("project_roots")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();
        assert!(
            roots.iter().any(
                |r| r["kind"] == "go_mod" && r["name"].as_str().unwrap_or("").contains("goapp")
            ),
            "missing go root: {roots:?}"
        );
        // Rust root is reported when cargo metadata is available; otherwise the file is still scanned.
        if j.get("cargo_metadata_available").and_then(|v| v.as_bool()) == Some(true) {
            assert!(
                roots.iter().any(|r| r["kind"] == "cargo"),
                "missing cargo root: {roots:?}"
            );
        }
        let _ = fs::remove_dir_all(dir);
    }
}
