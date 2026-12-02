#!/usr/bin/env python3
import json, sys, os

# Conservative informational classifier v2; never a gate.
REFUSAL_CLASS = {
    "scheduled_refused": "unprovable_by_design",
    "receiver_conflict": "unprovable_by_design",
    "field_std_name_refused": "unprovable_by_design",
    "local_binding_refused": "unprovable_by_design",
    "field_bare_name_refused": "needs_fact",
    "field_no_receiver_type_refused": "needs_fact",
}
GO_BUILTINS = {"append","cap","clear","close","complex","copy","delete","imag","len","make","max","min","new","panic","print","println","real","recover"}
RUST_STD_LIKE = {"iter","into_iter","map","filter","collect","clone","unwrap","unwrap_or","unwrap_or_else","expect","ok","err","as_ref","as_mut","to_string","to_owned","len","is_empty","push","pop","insert","get","remove","contains","join","split","next","and_then","or_else","map_err","is_some","is_none","fmt","from","into","default","drop"}

def load(path):
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)

def classify_refusal(e):
    tiers = [l.get("tier", "") for l in e.get("lookups", []) if l.get("tier")]
    for t in tiers:
        if t in REFUSAL_CLASS:
            return REFUSAL_CLASS[t]
    return "needs_fact"

def classify_no_candidate(e):
    callee = (e.get("callee") or "").strip()
    if callee in GO_BUILTINS or callee in RUST_STD_LIKE:
        return "external_or_std"
    if e.get("resolution") == "refused":
        return "refused_unresolved"
    # qualified external package calls often land here; conservative
    if e.get("qualifiers"):
        return "external_or_std"
    return "needs_fact"

def counts(path, s):
    ev = s.get("call_evidence", [])
    dec, res, refused_tiers, refused_classes, nc_classes = {}, {}, {}, {}, {}
    refusal_codes, missing_facts = {}, {}
    for e in ev:
        d = e.get("decision", "unknown")
        r = e.get("resolution", "unknown")
        dec[d] = dec.get(d, 0) + 1
        res[r] = res.get(r, 0) + 1
        rc = e.get("refusal_code")
        mf = e.get("missing_fact")
        if rc: refusal_codes[rc] = refusal_codes.get(rc, 0) + 1
        if mf: missing_facts[mf] = missing_facts.get(mf, 0) + 1
        if r == "refused":
            tiers = ",".join(l.get("tier", "") for l in e.get("lookups", []) if l.get("tier")) or "refused"
            refused_tiers[tiers] = refused_tiers.get(tiers, 0) + 1
            c = classify_refusal(e)
            refused_classes[c] = refused_classes.get(c, 0) + 1
        if d == "no_candidates":
            c = classify_no_candidate(e)
            nc_classes[c] = nc_classes.get(c, 0) + 1
    prov = s.get("provenance", {})
    bc = s.get("build_context", {})
    bctx = []
    if bc.get("goos"): bctx.append(f"goos={bc['goos']}")
    if bc.get("goarch"): bctx.append(f"goarch={bc['goarch']}")
    if bc.get("go_tags"): bctx.append("tags=" + ",".join(bc["go_tags"]))
    top_refused = ", ".join(f"{k}={v}" for k, v in sorted(refused_tiers.items(), key=lambda x: (-x[1],x[0]))[:4]) or "-"
    top_codes = ", ".join(f"{k}={v}" for k, v in sorted(refusal_codes.items(), key=lambda x: (-x[1],x[0]))[:4]) or "-"
    top_missing = ", ".join(f"{k}={v}" for k, v in sorted(missing_facts.items(), key=lambda x: (-x[1],x[0]))[:4]) or "-"
    return {
        "file": os.path.basename(path),
        "files": s.get("files", 0),
        "units": s.get("unit_count", 0),
        "edges": s.get("calls_edges", 0),
        "frontends": ",".join(s.get("frontends", [])) or "-",
        "roots": len(s.get("project_roots", [])),
        "ambiguous": dec.get("ambiguous", 0),
        "refused": res.get("refused", 0),
        "no_candidates": dec.get("no_candidates", 0),
        "nc_external_std": nc_classes.get("external_or_std", 0),
        "nc_needs_fact": nc_classes.get("needs_fact", 0),
        "nc_refused_unresolved": nc_classes.get("refused_unresolved", 0),
        "recursive": dec.get("recursive", 0),
        "basis0": prov.get("edges_without_basis", 0),
        "heur": prov.get("heuristic_edges", 0),
        "ref_unprovable": refused_classes.get("unprovable_by_design", 0),
        "ref_needs_fact": refused_classes.get("needs_fact", 0),
        "build": " ".join(bctx) or "-",
        "top_refused": top_refused,
        "top_refusal_codes": top_codes,
        "top_missing_facts": top_missing,
    }

def render(rows):
    cols = ["file","files","units","edges","ambiguous","refused","ref_unprovable","ref_needs_fact","no_candidates","nc_external_std","nc_needs_fact","nc_refused_unresolved","recursive","basis0","heur","frontends","roots","build","top_refused","top_refusal_codes","top_missing_facts"]
    out = ["| " + " | ".join(cols) + " |", "|" + "|".join(["---"]*len(cols)) + "|"]
    for r in rows:
        out.append("| " + " | ".join(str(r.get(c,"-")) for c in cols) + " |")
    out.append("")
    out.append("_classifier=v2 conservative informational; no_candidates split is heuristic, never a gate_")
    return "\n".join(out)

def main():
    args = sys.argv[1:]
    json_out = "--json" in args
    args = [a for a in args if a != "--json"]
    if not args:
        print("usage: lore-scorecard.py [--json] <scan.json> [more.json...]", file=sys.stderr)
        sys.exit(2)
    rows = [counts(p, load(p)) for p in args]
    if json_out:
        print(json.dumps({"classifier": "v2-conservative-informational", "rows": rows}, indent=2))
    else:
        print(render(rows))
    contract_bad = [r["file"] for r in rows if r["basis0"] != 0 or r["heur"] != 0]
    quality_bad = [r["file"] for r in rows if r["ambiguous"] != 0]
    if contract_bad:
        print(f"\nERROR: contract drift in {', '.join(contract_bad)}", file=sys.stderr); sys.exit(2)
    if quality_bad:
        print(f"\nWARN: ambiguous decisions in {', '.join(quality_bad)}", file=sys.stderr); sys.exit(1)

if __name__ == "__main__":
    main()
