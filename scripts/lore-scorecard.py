#!/usr/bin/env python3
import json, sys, os

def load(path):
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)

def counts(path, s):
    ev = s.get("call_evidence", [])
    dec = {}
    res = {}
    refused_tiers = {}
    for e in ev:
        d = e.get("decision", "unknown")
        r = e.get("resolution", "unknown")
        dec[d] = dec.get(d, 0) + 1
        res[r] = res.get(r, 0) + 1
        if r == "refused":
            tiers = ",".join(l.get("tier", "") for l in e.get("lookups", []) if l.get("tier"))
            tiers = tiers or "refused"
            refused_tiers[tiers] = refused_tiers.get(tiers, 0) + 1
    top_refused = ", ".join(f"{k}={v}" for k, v in sorted(refused_tiers.items(), key=lambda x: -x[1])[:4]) or "-"
    prov = s.get("provenance", {})
    bc = s.get("build_context", {})
    bctx = []
    if bc.get("goos"): bctx.append(f"goos={bc['goos']}")
    if bc.get("goarch"): bctx.append(f"goarch={bc['goarch']}")
    if bc.get("go_tags"): bctx.append("tags=" + ",".join(bc["go_tags"]))
    return {
        "file": os.path.basename(path),
        "files": s.get("files", 0),
        "units": s.get("unit_count", 0),
        "edges": s.get("calls_edges", 0),
        "frontends": ",".join(s.get("frontends", [])) or "-",
        "roots": len(s.get("project_roots", [])),
        "ambiguous": dec.get("ambiguous", 0),
        "edge": dec.get("edge", 0),
        "no_candidates": dec.get("no_candidates", 0),
        "recursive": dec.get("recursive", 0),
        "refused": res.get("refused", 0),
        "basis0": prov.get("edges_without_basis", 0),
        "heur": prov.get("heuristic_edges", 0),
        "build": " ".join(bctx) or "-",
        "top_refused": top_refused,
    }

def main():
    if len(sys.argv) < 2:
        print("usage: lore-scorecard.py <scan.json> [more.json...]", file=sys.stderr)
        sys.exit(2)
    rows = [counts(p, load(p)) for p in sys.argv[1:]]
    cols = ["file","files","units","edges","ambiguous","refused","no_candidates","recursive","basis0","heur","frontends","roots","build","top_refused"]
    print("| " + " | ".join(cols) + " |")
    print("|" + "|".join(["---"]*len(cols)) + "|")
    for r in rows:
        print("| " + " | ".join(str(r[c]) for c in cols) + " |")
    bad = [r["file"] for r in rows if r["ambiguous"] != 0 or r["basis0"] != 0 or r["heur"] != 0]
    if bad:
        print(f"\nWARN: proof drift in {', '.join(bad)}", file=sys.stderr)
        sys.exit(1)

if __name__ == "__main__":
    main()
