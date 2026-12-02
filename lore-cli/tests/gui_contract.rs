//! Contract for the compiled-in GUI viewer.
//!
//! The viewer HTML/JS is embedded in the binary, so a missing DOM id or a
//! removed daemon endpoint cannot be caught by the Rust type system. These
//! tests make CI notice such regressions instead of discovering them by hand
//! in a browser.

use std::collections::BTreeSet;

const HTML: &str = include_str!("../assets/gui.html");
const GUI_JS: &str = include_str!("../assets/gui.js");
const GUI_RS: &str = include_str!("../src/gui.rs");

fn is_id_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// Collect literal `id="name"` attributes. JS string fragments that happen to
/// contain `id="..."` are ignored by requiring an identifier-shaped name and a
/// closing quote immediately after it.
fn defined_ids(html: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = html;
    while let Some(at) = rest.find("id=\"") {
        rest = &rest[at + 4..];
        let name: String = rest.chars().take_while(|c| is_id_char(*c)).collect();
        if !name.is_empty() && rest[name.len()..].starts_with('"') {
            out.insert(name);
        }
    }
    out
}

/// Collect literal `getElementById("name")` references only.
fn referenced_ids(html: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut rest = html;
    while let Some(at) = rest.find("getElementById(\"") {
        rest = &rest[at + 16..];
        let name: String = rest.chars().take_while(|c| is_id_char(*c)).collect();
        if !name.is_empty() && rest[name.len()..].starts_with("\")") {
            out.insert(name);
        }
    }
    out
}

#[test]
fn every_element_reference_has_a_matching_id() {
    let defined = defined_ids(HTML);
    let referenced = referenced_ids(GUI_JS);
    let missing: Vec<_> = referenced.difference(&defined).cloned().collect();
    assert!(
        missing.is_empty(),
        "JS references DOM ids that do not exist in the HTML: {missing:?}"
    );
}

#[test]
fn required_interaction_ids_are_present() {
    let ids = defined_ids(HTML);
    // Losing any of these silently breaks a control or makes the viewer blank.
    let required = [
        "app",
        "stage",
        "sigma",
        "bp",
        "ring",
        "tip",
        "hud-status",
        "hud-graph",
        "casebar",
        "hash",
        "chip-contract",
        "chip-gate",
        "ticker",
        "rev",
        "topo-body",
        "stats",
        "gate",
        "evidence",
        "absent",
        "dossier",
        "callinfo",
        "notes",
        "timeline",
        "tabs",
        "right-rail",
        "toggle-left",
        "toggle-right",
        "q",
        "fit",
        "callers",
        "callees",
        "setA",
        "setB",
        "trace",
        "layout",
        "focus",
        "clearfocus",
        "blueprint",
        "bphubs",
        "openfolder",
        "opensource",
        "usecurrent",
        "up",
        "refreshbrowse",
        "browsepath",
        "browse",
        "selected",
        "projname",
        "note",
        "bookmark",
        "showAbsent",
    ];
    let missing: Vec<_> = required
        .iter()
        .filter(|name| !ids.contains(**name))
        .copied()
        .collect();
    assert!(missing.is_empty(), "missing required GUI ids: {missing:?}");
}

#[test]
fn required_daemon_endpoints_are_present() {
    for endpoint in [
        "/api/health",
        "/api/snapshot",
        "/api/case",
        "/api/browse",
        "/api/rootfor",
        "/api/unit?id=",
        "/api/open",
        "/events",
    ] {
        assert!(
            GUI_RS.contains(endpoint),
            "daemon endpoint {endpoint} was removed from gui.rs"
        );
        assert!(
            GUI_JS.contains(endpoint) || endpoint == "/events",
            "viewer no longer calls endpoint {endpoint}"
        );
    }
}

#[test]
fn blueprint_hit_test_has_no_name_collision() {
    // A previous regression declared `bpHit` as both an array and a function;
    // the function declaration won and every click threw. Pin the fix.
    assert!(
        GUI_JS.contains("function bpPick("),
        "blueprint hit-test function missing"
    );
    assert!(
        GUI_JS.contains("bpPick(e.clientX-r.left"),
        "blueprint click must use bpPick"
    );
}

#[test]
fn viewer_loads_application_from_separate_asset() {
    assert!(
        HTML.contains("<script src=\"/gui.js\"></script>"),
        "viewer must load the application from /gui.js"
    );
    assert!(
        GUI_RS.contains("path == \"/gui.js\""),
        "daemon must serve /gui.js"
    );
    assert!(
        !HTML.contains("getElementById("),
        "application JS must live in gui.js, not inline in the HTML"
    );
}

#[test]
fn viewer_surfaces_frontend_in_casebar() {
    assert!(
        GUI_JS.contains("FRONTEND"),
        "viewer should surface frontend identity in the case bar/ticker"
    );
}
