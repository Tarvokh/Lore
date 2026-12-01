#!/usr/bin/env python3
import json, sys, os, time, subprocess

# Conservative v1 classifier: informational only, never a gate.
REFUSAL_CLASS = {
    "scheduled_refused": "unprovable_by_design",
    "receiver_conflict": "unprovable_by_design",
    "field_std_name_refused": "unprovable_by_design",
    "local_binding_refused": "unprovable_by_design",
    "field_bare_name_refused": "needs_fact",
    "field_no_receiver_type_refused": "needs_fact",
}
NO_CANDIDATE_CLASS = "needs_fact_or_external"

def load(path):
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)

def classify_refusal(e):
    tiers = [l.get("tier", "") for l in e.get("lookups", []) if l.get("tier")]
    for t in tiers:
        if t in REFUSAL_CLASS:
            return REFUSAL_CLASS[t]
    return "needs_fact"

def counts(path, s):
    ev = s.get("call_evidence", [])
    dec, res, refused_tiers, refused_classes = {}, {}, {}, {}
    for e in ev:
        d = e.get("decision", "unknown")
        r = e.get("resolution", "unknown")
        dec[d] = dec.get(d, 0) + 1
        res[r] = res.get(r, 0) + 1
        if r == "refused":
            tiers = ",".join(l.get("tier", "") for l in e.get("lookups", []) if l.get("tier")) or "refused"
            refused_tiers[tiers] = refused_tiers.get(tiers, 0) + 1
            c = classify_refusal(e)
            refused_classes[c] = refused_classes.get(c, 0) + 1
    nc = dec.get("no_candidates", 0)
    prov = s.get("provenance", {})
    bc = s.get("build_context", {})
    bctx = []
    if bc.get("goos"): bctx.append(f"goos={bc['goos']}")
    if bc.get("goarch"): bctx.append(f"goarch={bc['goarch']}")
    if bc.get("go_tags"): bctx.append("tags=" + ",".join(bc["go_tags"]))
    top_refused = ", ".join(f"{k}={v}" for k, v in sorted(refused_tiers.items(), key=lambda x: -x[1])[:4]) or "-"
    return {
        "file": os.path.basename(path),
        "files": s.get("files", 0),
        "units": s.get("unit_count", 0),
        "edges": s.get("calls_edges", 0),
        "frontends": ",".join(s.get("frontends", [])) or "-",
        "roots": len(s.get("project_roots", [])),
        "ambiguous": dec.get("ambiguous", 0),
        "refused": res.get("refused", 0),
        "no_candidates": nc,
        "recursive": dec.get("recursive", 0),
        "basis0": prov.get("edges_without_basis", 0),
        "heur": prov.get("heuristic_edges", 0),
        "ref_unprovable": refused_classes.get("unprovable_by_design", 0),
        "ref_needs_fact": refused_classes.get("needs_fact", 0),
        "nc_external_or_fact": nc,  # conservative v1: no_candidates not yet split
        "build": " ".join(bctx) or "-",
        "top_refused": top_refused,
    }

def render(rows):
    cols = ["file","files","units","edges","ambiguous","refused","ref_unprovable","ref_needs_fact","no_candidates","recursive","basis0","heur","frontends","roots","build","top_refused"]
    out = []
    out.append("| " + " | ".join(cols) + " |")
    out.append("|" + "|".join(["---"]*len(cols)) + "|")
    for r in rows:
        out.append("| " + " | ".join(str(r[c]) for c in cols) + " |")
    out.append("")
    out.append("_classifier=v1 conservative informational; no_candidates not split yet_")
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
        print(json.dumps({"classifier": "v1-conservative-informational", "rows": rows}, indent=2))
    else:
        print(render(rows))
    bad = [r["file"] for r in rows if r["ambiguous"] != 0 or r["basis0"] != 0 or r["heur"] != 0]
    if bad:
        print(f"\nWARN: proof drift in {', '.join(bad)}", file=sys.stderr)
        sys.exit(1)

if __name__ == "__main__":
    main()
