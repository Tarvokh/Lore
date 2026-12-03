//! Unit tests extracted from `resolve.rs`.

use super::*;

fn reexport(path: &[&str]) -> UseDecl {
    UseDecl {
        alias: "item".to_string(),
        path: path.iter().map(|segment| (*segment).to_string()).collect(),
        is_glob: false,
        is_pub: true,
        module_path: Vec::new(),
        alias_explicit: false,
    }
}

#[test]
fn reexport_search_continues_after_a_module_key_that_resolves_nothing() {
    let target = UnitId::from_stable_parts(UnitKind::Function, "crates/a/src/real.rs", "item");
    let mut index = CallIndex::default();
    // No bare entry on purpose: the first group has nothing to fall back
    // to, so only continuing to the second module key can find `target`.
    index
        .scoped
        .insert("a::real::item".to_string(), vec![target.clone()]);
    let mut reexports = HashMap::new();
    reexports.insert(
        "a::outer::inner".to_string(),
        vec![reexport(&["a", "missing", "item"])],
    );
    reexports.insert(
        "a::inner".to_string(),
        vec![reexport(&["a", "real", "item"])],
    );

    let path = vec!["outer".to_string(), "inner".to_string(), "item".to_string()];
    let mut candidates = HashSet::new();
    let mut trace = Vec::new();
    let crate_map = CrateMap::path_only();
    let files = HashMap::new();
    let module_scopes = HashMap::new();
    let self_scopes = HashMap::new();
    let aliases_by_caller = HashMap::new();
    let go_package_names = HashMap::new();
    let types = TypeEnv::default();
    let ctx = ResolveCtx {
        index: &index,
        files: &files,
        module_scopes: &module_scopes,
        self_scopes: &self_scopes,
        aliases_by_caller: &aliases_by_caller,
        reexports: &reexports,
        crate_map: &crate_map,
        go_package_names: &go_package_names,
        types: &types,
    };
    let mut lookup = LookupOut {
        out: &mut candidates,
        trace: &mut trace,
    };
    extend_reexport_candidates(&path, "item", Some("a"), &ctx, &mut lookup);

    assert_eq!(candidates, HashSet::from([target]));
}
