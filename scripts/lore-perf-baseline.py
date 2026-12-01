#!/usr/bin/env python3
import argparse, json, os, subprocess, sys, time, tempfile

def run_scan(lore, target, root):
    out = tempfile.NamedTemporaryFile(delete=False, suffix=".json")
    out.close()
    cmd = [lore, "scan", target, "--root", root, "--json"]
    t0 = time.perf_counter()
    p = subprocess.run(cmd, stdout=open(out.name, "wb"), stderr=subprocess.DEVNULL)
    dt = time.perf_counter() - t0
    if p.returncode != 0:
        os.unlink(out.name)
        raise RuntimeError(f"scan failed: {p.returncode}")
    with open(out.name, "r", encoding="utf-8-sig") as f:
        s = json.load(f)
    os.unlink(out.name)
    return dt, s

def main():
    ap = argparse.ArgumentParser(description="Lore perf baseline (wall-clock, deterministic fields)")
    ap.add_argument("target")
    ap.add_argument("--root", default=None)
    ap.add_argument("--lore", default="lore")
    ap.add_argument("--runs", type=int, default=1)
    ap.add_argument("--json", action="store_true")
    args = ap.parse_args()
    root = args.root or args.target
    runs = []
    for _ in range(max(1, args.runs)):
        dt, s = run_scan(args.lore, args.target, root)
        runs.append({
            "seconds": round(dt, 3),
            "files": s.get("files", 0),
            "units": s.get("unit_count", 0),
            "edges": s.get("calls_edges", 0),
            "ambiguous": sum(1 for e in s.get("call_evidence", []) if e.get("decision") == "ambiguous"),
            "basis0": s.get("provenance", {}).get("edges_without_basis", 0),
            "heur": s.get("provenance", {}).get("heuristic_edges", 0),
        })
    avg = sum(r["seconds"] for r in runs) / len(runs)
    res = {"target": args.target, "runs": runs, "avg_seconds": round(avg, 3)}
    if args.json:
        print(json.dumps(res, indent=2))
    else:
        r = runs[-1]
        print(f"target={args.target} avg_s={res['avg_seconds']} files={r['files']} units={r['units']} edges={r['edges']} ambiguous={r['ambiguous']} basis0={r['basis0']} heur={r['heur']}")
        if any(r["basis0"] or r["heur"] for r in runs):
            print("WARN: proof contract drift", file=sys.stderr); sys.exit(1)

if __name__ == "__main__":
    main()
