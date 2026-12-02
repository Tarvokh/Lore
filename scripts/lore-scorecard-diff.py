#!/usr/bin/env python3
import json, sys
KEYS = ["ambiguous","refused","no_candidates","recursive","basis0","heur","edges","units","files"]
EXTRA = ["top_refusal_codes","top_missing_facts"]
def load(p):
    with open(p,"r",encoding="utf-8-sig") as f: j=json.load(f)
    return {r["file"]:r for r in j.get("rows",[])}
if len(sys.argv)!=3:
    print("usage: lore-scorecard-diff.py <baseline.json> <current.json>", file=sys.stderr); sys.exit(2)
b,c = load(sys.argv[1]), load(sys.argv[2])
bad=0
for f in sorted(set(b)|set(c)):
    B,C=b.get(f,{}),c.get(f,{})
    changes=[f"{k}:{B.get(k,0)}->{C.get(k,0)}" for k in KEYS if B.get(k,0)!=C.get(k,0)]
    for k in EXTRA:
        bv,cv=B.get(k,"-"),C.get(k,"-")
        if bv!=cv: changes.append(f"{k}:{bv}=>{cv}")
    if changes:
        print(f"{f}: "+", ".join(changes))
        if any(k in ("ambiguous","basis0","heur") for k in KEYS if B.get(k,0)!=C.get(k,0)):
            bad=1
sys.exit(bad)
