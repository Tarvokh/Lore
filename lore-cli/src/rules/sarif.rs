//! Deterministic SARIF 2.1.0 report generation for GitHub Code Scanning.

/// Extract a workspace-relative artifact URI from a rule failure detail when
/// possible (for `[path_rules]` violations formatted as `<file> -> <target>`),
/// falling back to the config file (`lore.toml`) for package-level rules.
fn sarif_artifact_uri(detail: &str, default_uri: &str) -> String {
    if let Some((lhs, _)) = detail.split_once(" -> ") {
        let candidate = lhs.trim().split("::").next().unwrap_or(lhs.trim()).trim();
        if candidate.contains('/')
            || candidate.ends_with(".rs")
            || candidate.ends_with(".go")
            || candidate.ends_with(".toml")
        {
            return candidate.replace('\\', "/");
        }
    }
    default_uri.replace('\\', "/")
}

/// Build a deterministic SARIF 2.1.0 report for GitHub Code Scanning / PR annotations.
pub(crate) fn build_sarif_report(
    rule_failures: &[(String, String)],
    policy_failures: &[(String, String)],
    default_artifact_uri: &str,
) -> serde_json::Value {
    let mut rule_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let mut results: Vec<serde_json::Value> = Vec::new();

    for (rule, detail) in rule_failures {
        let id = format!("lore/rules/{rule}");
        rule_ids.insert(id.clone());
        let uri = sarif_artifact_uri(detail, default_artifact_uri);
        results.push(serde_json::json!({
            "ruleId": id,
            "level": "error",
            "message": { "text": format!("{rule}: {detail}") },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": uri }
                }
            }]
        }));
    }

    for (rule, detail) in policy_failures {
        let id = format!("lore/policy/{rule}");
        rule_ids.insert(id.clone());
        results.push(serde_json::json!({
            "ruleId": id,
            "level": "error",
            "message": { "text": format!("policy {rule}: {detail}") },
            "locations": [{
                "physicalLocation": {
                    "artifactLocation": { "uri": default_artifact_uri.replace('\\', "/") }
                }
            }]
        }));
    }

    let rules: Vec<serde_json::Value> = rule_ids
        .into_iter()
        .map(|id| {
            serde_json::json!({
                "id": id,
                "shortDescription": { "text": format!("LORE architectural rule: {id}") }
            })
        })
        .collect();

    serde_json::json!({
        "$schema": "https://json.schemastore.org/sarif-2.1.0.json",
        "version": "2.1.0",
        "runs": [{
            "tool": {
                "driver": {
                    "name": "LORE",
                    "version": env!("CARGO_PKG_VERSION"),
                    "informationUri": "https://github.com/Tarvokh/Lore",
                    "rules": rules
                }
            },
            "results": results
        }]
    })
}
