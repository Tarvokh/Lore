use super::*;

mod basic_tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn find_cycle_detects_triangle() {
        let mut edges = BTreeSet::new();
        edges.insert(("A".to_string(), "B".to_string()));
        edges.insert(("B".to_string(), "C".to_string()));
        edges.insert(("C".to_string(), "A".to_string()));
        let cycle = find_cycle(&edges);
        assert!(cycle.is_some());
        let c = cycle.unwrap();
        assert_eq!(c.first(), c.last());
    }

    #[test]
    fn find_cycle_none_for_dag() {
        let mut edges = BTreeSet::new();
        edges.insert(("A".to_string(), "B".to_string()));
        edges.insert(("B".to_string(), "C".to_string()));
        assert!(find_cycle(&edges).is_none());
    }

    #[test]
    fn check_package_rules_lore_ok() {
        let packages = vec![
            "lore-cli".to_string(),
            "lore-ir".to_string(),
            "lore-parser".to_string(),
        ];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-cli".to_string(), "lore-ir".to_string()));
        edges.insert(("lore-cli".to_string(), "lore-parser".to_string()));
        edges.insert(("lore-parser".to_string(), "lore-ir".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(
            failures.is_empty(),
            "expected no failures, got {:?}",
            failures
        );
    }

    #[test]
    fn check_package_rules_ir_upward_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-ir".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-ir".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures
            .iter()
            .any(|(r, _)| r == "ir_does_not_depend_upward"));
    }

    #[test]
    fn check_package_rules_parser_to_cli_fails() {
        let packages = vec!["lore-cli".to_string(), "lore-parser".to_string()];
        let mut edges = BTreeSet::new();
        edges.insert(("lore-parser".to_string(), "lore-cli".to_string()));
        let config = PackageRulesConfig::default();
        let failures = check_package_rules_with_config(&packages, &edges, &config);
        assert!(!failures.is_empty());
        assert!(failures
            .iter()
            .any(|(r, _)| r == "parser_does_not_depend_on_cli"));
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn load_package_rules_from_file() {
        let dir = std::env::temp_dir().join("lore_test_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        let mut f = std::fs::File::create(&path).unwrap();
        writeln!(f, "[package_rules]").unwrap();
        writeln!(f, "deny_cycles = true").unwrap();
        writeln!(f, "forbid = [").unwrap();
        writeln!(f, "  [\"a\", \"b\"],").unwrap();
        writeln!(f, "]").unwrap();
        f.flush().unwrap();

        let config = load_package_rules(&path).unwrap();
        assert!(config.deny_cycles);
        assert_eq!(
            config.forbid_pairs(),
            vec![("a".to_string(), "b".to_string())]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_package_rules_missing_returns_err() {
        let path = std::path::Path::new("/nonexistent/lore.toml");
        assert!(load_package_rules(path).is_err());
    }

    #[test]
    fn load_package_rules_malformed_returns_err() {
        let dir = std::env::temp_dir().join("lore_test_bad_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        std::fs::write(&path, "this is not valid toml [[[[").unwrap();
        assert!(load_package_rules(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn call_graph_policy_is_optional_and_explicit() {
        let dir = std::env::temp_dir().join("lore_test_call_graph_config");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("lore.toml");
        std::fs::write(&path, "[package_rules]\nforbid = []\n").unwrap();
        assert_eq!(
            load_call_graph_config(&path).unwrap().max_heuristic_edges,
            None
        );

        std::fs::write(
            &path,
            "[package_rules]\nforbid = []\n[call_graph]\nmax_heuristic_edges = 0\n",
        )
        .unwrap();
        assert_eq!(
            load_call_graph_config(&path).unwrap().max_heuristic_edges,
            Some(0)
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn default_config_matches_lore_policy() {
        let config = PackageRulesConfig::default();
        assert!(config.deny_cycles);
        assert!(config
            .forbid_pairs()
            .contains(&("lore-ir".to_string(), "lore-cli".to_string())));
        assert!(config
            .forbid_pairs()
            .contains(&("lore-ir".to_string(), "lore-parser".to_string())));
        assert!(config
            .forbid_pairs()
            .contains(&("lore-parser".to_string(), "lore-cli".to_string())));
    }
}

#[cfg(test)]
mod config_discovery_tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn resolve_config_from_scan_root() {
        let tmp = std::env::temp_dir().join("lore_test_scanroot");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        // Create lore.toml in tmp
        let mut f = std::fs::File::create(tmp.join("lore.toml")).unwrap();
        writeln!(f, "[package_rules]").unwrap();
        writeln!(f, "deny_cycles = true").unwrap();
        writeln!(f, "forbid = []").unwrap();
        f.flush().unwrap();

        // Create scan JSON with root field pointing to tmp
        let scan_json = serde_json::json!({
            "root": tmp.to_string_lossy(),
            "packages": ["a", "b"],
            "package_dependency_edges": [{"from": "a", "to": "b"}],
            "units": []
        })
        .to_string();
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, &scan_json).unwrap();

        let resolved = resolve_config_path(&scan_path, None);
        assert_eq!(resolved, Some(tmp.join("lore.toml")));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn call_graph_policy_enforces_only_configured_heuristic_cap() {
        let tmp = std::env::temp_dir().join("lore_test_call_graph_policy");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":0,"heuristic_edges":3},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"},{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"},{"edge_added":true,"decision":"edge","resolution":"heuristic","fact_link":"none"}]}"#,
        )
        .unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[call_graph]\nmax_heuristic_edges = 0\n").unwrap();

        let unset = evaluate_call_graph_policy(&scan_path, None).unwrap();
        assert!(unset.ok(), "unset policy must remain visible-only");
        assert_eq!(unset.heuristic_edges, Some(3));

        let capped = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!capped.ok());
        assert_eq!(capped.exit_code, 1);
        assert!(capped
            .failures
            .iter()
            .any(|(rule, _)| rule == "max_heuristic_edges"));

        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":1,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"refused","fact_link":"none"}]}"#,
        )
        .unwrap();
        let bad = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(bad.exit_code, 1);
        assert!(bad
            .failures
            .iter()
            .any(|(rule, _)| rule == "edge_without_basis"));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn fixture_forbid_exit_1() {
        let tmp = std::env::temp_dir().join("lore_test_forbid");
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // Create lore.toml forbidding a->b
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = [[\"a\", \"b\"]]\n",
        )
        .unwrap();

        // Create scan JSON with edge a->b
        let scan_json = r#"{"packages": ["a","b"], "package_dependency_edges": [{"from":"a","to":"b"}], "units": []}"#;
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, scan_json).unwrap();

        let (code, failures) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code, 1);
        assert!(!failures.is_empty());

        // Empty forbid → exit 0
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = []\n",
        )
        .unwrap();
        let (code2, _) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code2, 0);

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_recomputes_provenance_from_call_evidence() {
        let tmp = std::env::temp_dir().join(format!("lore_test_tampered_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"provenance":{"edges_without_basis":0,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"refused","fact_link":"none"}]}"#,
        )
        .unwrap();
        let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!policy.ok());
        assert_eq!(policy.edges_without_basis, Some(1));
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "invalid_edge_evidence"));
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "provenance_mismatch"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_rejects_missing_or_unknown_evidence_fields() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_evidence_fields_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        for record in [
            // Missing fact_link used to be read as "" and counted as based.
            r#"{"edge_added":true,"decision":"edge","resolution":"inferred"}"#,
            r#"{"edge_added":true,"decision":"edge","resolution":"inferred","fact_link":"bogus"}"#,
            r#"{"edge_added":true,"decision":"edge","resolution":"mystery","fact_link":"none"}"#,
            r#"{"decision":"edge","resolution":"inferred","fact_link":"literal"}"#,
        ] {
            let json = format!(
                r#"{{"provenance":{{"edges_without_basis":0,"heuristic_edges":0}},"call_evidence":[{record}]}}"#
            );
            std::fs::write(&scan_path, json).unwrap();
            let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
            assert!(
                policy
                    .failures
                    .iter()
                    .any(|(rule, _)| rule == "invalid_edge_evidence"),
                "malformed record must fail: {record}"
            );
            assert_eq!(policy.exit_code, 1);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn policy_requires_evidence_for_declared_calls_edges() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_calls_counter_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(&config_path, "[package_rules]\nforbid = []\n").unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"calls_edges":2,"provenance":{"edges_without_basis":0,"heuristic_edges":0},"call_evidence":[{"edge_added":true,"decision":"edge","resolution":"exact","fact_link":"none"}]}"#,
        )
        .unwrap();
        let policy = evaluate_call_graph_policy(&scan_path, Some(&config_path)).unwrap();
        assert!(!policy.ok());
        assert!(policy
            .failures
            .iter()
            .any(|(rule, _)| rule == "unexplained_calls_edge"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn strict_config_keeps_missing_package_data_exit_2() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_strict_exit_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\nforbid = [[\"lore-ir\", \"lore-cli\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(&scan_path, r#"{"packages":["a"],"units":[]}"#).unwrap();
        let code = run_rules_with_config(&scan_path, true, Some(&config_path), true).unwrap();
        assert_eq!(code, 2, "missing package_dependency_edges must stay exit 2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn strict_config_keeps_malformed_package_data_exit_2() {
        let tmp =
            std::env::temp_dir().join(format!("lore_test_strict_malformed_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        std::fs::write(
            &config_path,
            "[package_rules]\nforbid = [[\"lore-ir\", \"lore-cli\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{"packages":["a"],"package_dependency_edges":"not-an-array","units":[]}"#,
        )
        .unwrap();
        let code = run_rules_with_config(&scan_path, true, Some(&config_path), true).unwrap();
        assert_eq!(code, 2, "a present but non-array field must stay exit 2");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn path_rules_forbid_cross_boundary_calls_cross_platform() {
        let tmp = std::env::temp_dir().join(format!("lore_test_path_rules_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let config_path = tmp.join("lore.toml");
        // Verify Windows-style backslashes in lore.toml normalize cleanly on Linux and Windows.
        std::fs::write(
            &config_path,
            "[package_rules]\ndeny_cycles = true\nforbid = []\n\n[path_rules]\nforbid = [[\"src\\\\domain\", \"src/infra\"]]\n",
        )
        .unwrap();
        let scan_path = tmp.join("scan.json");
        std::fs::write(
            &scan_path,
            r#"{
                "packages": ["app"],
                "package_dependency_edges": [],
                "units": [
                    {"id": "u1", "name": "place_order", "file_path": "src/domain/order.rs"},
                    {"id": "u2", "name": "sql_insert", "file_path": "src/infra/db.rs"}
                ],
                "call_evidence": [
                    {"from": "u1", "to": "u2", "decision": "edge", "resolution": "exact"}
                ]
            }"#,
        )
        .unwrap();
        let (code, failures) = evaluate_rules_with_config(&scan_path, Some(&config_path)).unwrap();
        assert_eq!(code, 1);
        assert_eq!(failures.len(), 1);
        assert_eq!(failures[0].0, "path_forbid");
        assert!(failures[0]
            .1
            .contains("src/domain/order.rs::place_order -> src/infra/db.rs::sql_insert"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn sarif_report_is_valid_2_1_0_and_extracts_path_rule_uris() {
        let rule_failures = vec![
            (
                "path_forbid".to_string(),
                "src/domain/order.rs::place_order -> src/infra/db.rs::sql_insert".to_string(),
            ),
            (
                "package_forbid".to_string(),
                "lore-ir -> lore-cli".to_string(),
            ),
        ];
        let policy_failures = vec![(
            "edges_without_basis".to_string(),
            "edges_without_basis=1".to_string(),
        )];
        let sarif = build_sarif_report(&rule_failures, &policy_failures, "lore.toml");
        assert_eq!(sarif["version"], "2.1.0");
        assert_eq!(sarif["runs"][0]["tool"]["driver"]["name"], "LORE");
        let results = sarif["runs"][0]["results"].as_array().unwrap();
        assert_eq!(results.len(), 3);
        assert_eq!(
            results[0]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "src/domain/order.rs"
        );
        assert_eq!(
            results[1]["locations"][0]["physicalLocation"]["artifactLocation"]["uri"],
            "lore.toml"
        );
        assert_eq!(results[2]["ruleId"], "lore/policy/edges_without_basis");
    }
}
