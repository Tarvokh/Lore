//! Read-only topology projection: scan JSON -> self-contained HTML viewer.
//!
//! The viewer shows a deterministic containment tree (repo -> package -> file
//! -> unit) with evidence-backed Calls edges layered on top. Layout is computed
//! in Rust; JavaScript only draws and handles interaction. No clock, randomness,
//! network, or writes to the snapshot.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

use crate::error::CliError;

#[derive(Serialize)]
struct ViewNode {
    id: String,
    label: String,
    kind: String,
    file: String,
    package: String,
    parent: Option<String>,
    depth: u8,
    x: f64,
    y: f64,
    unit_count: usize,
    ghost_count: usize,
}

#[derive(Serialize)]
struct ViewEdge {
    from: String,
    to: String,
    kind: String,
    basis: String,
    label: String,
    count: usize,
}

#[derive(Serialize)]
struct ViewLookup {
    tier: String,
    keys: Vec<String>,
    candidate_count: usize,
    matched: bool,
}

#[derive(Serialize)]
struct ViewEvidence {
    from: String,
    to: Option<String>,
    callee: String,
    decision: String,
    resolution: String,
    fact_link: String,
    receiver_type: Option<String>,
    receiver: Option<String>,
    lookups: Vec<ViewLookup>,
}

#[derive(Serialize)]
struct ViewData {
    graph_hash: String,
    calls_edges: u64,
    nodes: Vec<ViewNode>,
    edges: Vec<ViewEdge>,
    evidence: Vec<ViewEvidence>,
}

fn field_str<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn package_of(file: &str, packages: &BTreeSet<String>) -> String {
    let first = file.split('/').next().unwrap_or(file).replace('-', "_");
    if packages.contains(&first) {
        first
    } else {
        "(root)".to_string()
    }
}

fn projection(snapshot: &Value) -> Result<ViewData, CliError> {
    let units = snapshot
        .get("units")
        .and_then(Value::as_array)
        .ok_or_else(|| CliError::NotScanJson("missing units[]".into()))?;
    let graph_hash = field_str(snapshot, "graph_hash").unwrap_or("").to_string();
    let calls_edges = snapshot
        .get("calls_edges")
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let mut packages: BTreeSet<String> = BTreeSet::new();
    if let Some(pkgs) = snapshot.get("packages").and_then(Value::as_array) {
        for p in pkgs.iter().filter_map(Value::as_str) {
            packages.insert(p.replace('-', "_"));
        }
    }

    // Group units by their source file, then files by package.
    let mut files: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
    for u in units {
        let id = field_str(u, "id").unwrap_or("").to_string();
        if id.is_empty() {
            continue;
        }
        let file = field_str(u, "file_path").unwrap_or("").to_string();
        let name = field_str(u, "name").unwrap_or("").to_string();
        let kind = field_str(u, "kind").unwrap_or("").to_string();
        files.entry(file).or_default().push((id, name, kind));
    }
    for entries in files.values_mut() {
        entries.sort_by(|a, b| (&a.1, &a.0).cmp(&(&b.1, &b.0)));
    }
    let mut by_package: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for file in files.keys() {
        by_package
            .entry(package_of(file, &packages))
            .or_default()
            .push(file.clone());
    }

    let mut nodes: Vec<ViewNode> = Vec::new();
    let mut unit_parent: BTreeMap<String, String> = BTreeMap::new();
    let mut file_of_unit: BTreeMap<String, String> = BTreeMap::new();

    // Deterministic vertical bands: each package gets enough room for its files.
    let mut cursor = 90.0;
    let mut pkg_positions: BTreeMap<String, f64> = BTreeMap::new();
    let mut file_positions: BTreeMap<String, f64> = BTreeMap::new();
    for (pkg, pkg_files) in &by_package {
        let band = (pkg_files.len() as f64 * 52.0 + 80.0).max(180.0);
        let pkg_y = cursor + band / 2.0;
        pkg_positions.insert(pkg.clone(), pkg_y);
        nodes.push(ViewNode {
            id: format!("pkg:{pkg}"),
            label: pkg.clone(),
            kind: "package".into(),
            file: String::new(),
            package: pkg.clone(),
            parent: Some("root".into()),
            depth: 1,
            x: 360.0,
            y: pkg_y,
            unit_count: pkg_files
                .iter()
                .map(|f| files.get(f).map_or(0, Vec::len))
                .sum(),
            ghost_count: 0,
        });
        for (idx, file) in pkg_files.iter().enumerate() {
            let fy = cursor + 40.0 + idx as f64 * 52.0;
            file_positions.insert(file.clone(), fy);
            let entries = files.get(file).map(Vec::as_slice).unwrap_or(&[]);
            for (uid, _name, _kind) in entries {
                unit_parent.insert(uid.clone(), format!("file:{file}"));
                file_of_unit.insert(uid.clone(), file.clone());
            }
            nodes.push(ViewNode {
                id: format!("file:{file}"),
                label: file.rsplit('/').next().unwrap_or(file).to_string(),
                kind: "file".into(),
                file: file.clone(),
                package: pkg.clone(),
                parent: Some(format!("pkg:{pkg}")),
                depth: 2,
                x: 700.0,
                y: fy,
                unit_count: entries.len(),
                ghost_count: 0,
            });
            for (k, (uid, name, kind)) in entries.iter().enumerate() {
                // Grid, not a single tall column: bounds stay usable after expand.
                let cols = 8usize;
                let col = k % cols;
                let row = k / cols;
                let rows = entries.len().div_ceil(cols);
                let ux = 1040.0 + col as f64 * 18.0;
                let uy = fy + (row as f64 - (rows as f64 - 1.0) / 2.0) * 22.0;
                nodes.push(ViewNode {
                    id: uid.clone(),
                    label: name.clone(),
                    kind: kind.clone(),
                    file: file.clone(),
                    package: pkg.clone(),
                    parent: Some(format!("file:{file}")),
                    depth: 3,
                    x: ux,
                    y: uy,
                    unit_count: 0,
                    ghost_count: 0,
                });
            }
        }
        cursor += band;
    }
    let root_y = cursor / 2.0;
    nodes.insert(
        0,
        ViewNode {
            id: "root".into(),
            label: "repo".into(),
            kind: "root".into(),
            file: String::new(),
            package: String::new(),
            parent: None,
            depth: 0,
            x: 80.0,
            y: root_y,
            unit_count: units.len(),
            ghost_count: 0,
        },
    );

    // Structural edges (containment) are derived from the projection itself.
    let mut edges: Vec<ViewEdge> = Vec::new();
    for node in &nodes {
        if let Some(parent) = &node.parent {
            edges.push(ViewEdge {
                from: parent.clone(),
                to: node.id.clone(),
                kind: "contains".into(),
                basis: "exact".into(),
                label: String::new(),
                count: 1,
            });
        }
    }
    if let Some(pkg_edges) = snapshot
        .get("package_dependency_edges")
        .and_then(Value::as_array)
    {
        for e in pkg_edges {
            let (Some(from), Some(to)) = (field_str(e, "from"), field_str(e, "to")) else {
                continue;
            };
            let from = from.replace('-', "_");
            let to = to.replace('-', "_");
            edges.push(ViewEdge {
                from: format!("pkg:{from}"),
                to: format!("pkg:{to}"),
                kind: "package".into(),
                basis: "exact".into(),
                label: format!("{from} -> {to}"),
                count: 1,
            });
        }
    }

    let mut evidence: Vec<ViewEvidence> = Vec::new();
    let mut calls: BTreeMap<(String, String, String), usize> = BTreeMap::new();
    let mut ghosts: BTreeMap<String, usize> = BTreeMap::new();
    if let Some(records) = snapshot.get("call_evidence").and_then(Value::as_array) {
        for e in records {
            let from = field_str(e, "from").unwrap_or("").to_string();
            let to = field_str(e, "to").map(str::to_string);
            let callee = field_str(e, "callee").unwrap_or("").to_string();
            let decision = field_str(e, "decision").unwrap_or("").to_string();
            let resolution = field_str(e, "resolution").unwrap_or("").to_string();
            let fact_link = field_str(e, "fact_link").unwrap_or("").to_string();
            let receiver_type = field_str(e, "receiver_type").map(str::to_string);
            let receiver = field_str(e, "receiver").map(str::to_string);
            let lookups: Vec<ViewLookup> = e
                .get("lookups")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|l| ViewLookup {
                            tier: field_str(l, "tier").unwrap_or("").to_string(),
                            keys: l
                                .get("keys")
                                .and_then(Value::as_array)
                                .map(|a| {
                                    a.iter()
                                        .filter_map(Value::as_str)
                                        .take(3)
                                        .map(str::to_string)
                                        .collect()
                                })
                                .unwrap_or_default(),
                            candidate_count: l
                                .get("candidate_count")
                                .and_then(Value::as_u64)
                                .unwrap_or(0) as usize,
                            matched: l.get("matched").and_then(Value::as_bool).unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if decision != "edge" {
                if let Some(file) = file_of_unit.get(&from) {
                    *ghosts.entry(format!("file:{file}")).or_insert(0) += 1;
                }
            }
            if e.get("edge_added")
                .and_then(Value::as_bool)
                .unwrap_or(false)
            {
                if let Some(to) = &to {
                    let from_file = file_of_unit.get(&from).cloned().unwrap_or_default();
                    let to_file = file_of_unit.get(to).cloned().unwrap_or_default();
                    let key = (
                        format!("file:{from_file}"),
                        format!("file:{to_file}"),
                        resolution.clone(),
                    );
                    *calls.entry(key).or_insert(0) += 1;
                }
            }
            evidence.push(ViewEvidence {
                from,
                to,
                callee,
                decision,
                resolution,
                fact_link,
                receiver_type,
                receiver,
                lookups,
            });
        }
    }
    for ((from, to, basis), count) in calls {
        edges.push(ViewEdge {
            from,
            to,
            kind: "Calls".into(),
            basis,
            label: String::new(),
            count,
        });
    }
    for (file_id, count) in ghosts {
        if let Some(node) = nodes.iter_mut().find(|n| n.id == file_id) {
            node.ghost_count = count;
        }
    }

    edges.sort_by(|a, b| {
        (&a.kind, &a.from, &a.to, &a.basis, a.count)
            .cmp(&(&b.kind, &b.from, &b.to, &b.basis, b.count))
    });
    evidence.sort_by(|a, b| {
        (&a.from, &a.callee, &a.decision, &a.to).cmp(&(&b.from, &b.callee, &b.decision, &b.to))
    });

    Ok(ViewData {
        graph_hash,
        calls_edges,
        nodes,
        edges,
        evidence,
    })
}

const HTML_TEMPLATE: &str = r##"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<title>LORE topology</title>
<meta name="viewport" content="width=device-width,initial-scale=1">
<style>
  :root { --bg:#f6f8fc; --panel:#ffffff; --ink:#16213b; --dim:#64748b;
          --line:#d8dfec; --tree:#cbd5e1; --exact:#15803d; --inferred:#1d4ed8;
          --heuristic:#b45309; --ghost:#dc2626; --pkg:#6d28d9; --file:#0f766e;
          --unit:#334155; --accent:#2563eb; }
  * { box-sizing:border-box }
  html, body { height:100%; margin:0; overflow:hidden; background:var(--bg); color:var(--ink);
         font:13px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace }
  #app { display:grid; grid-template-columns:300px 1fr; height:100vh }
  aside { background:var(--panel); padding:16px; overflow:auto; border-right:1px solid var(--line) }
  h1 { font-size:15px; margin:0 0 4px; letter-spacing:.1em }
  h2 { font-size:11px; color:var(--dim); margin:18px 0 6px; text-transform:uppercase; letter-spacing:.08em }
  input[type=search] { width:100%; padding:8px; background:#f8fafc; color:var(--ink);
                       border:1px solid var(--line); border-radius:6px }
  label { display:block; margin:4px 0; cursor:pointer }
  .muted { color:var(--dim) }
  .pill { display:inline-block; padding:1px 7px; border-radius:9px; margin:2px 3px 2px 0;
          background:#eef2ff; font-size:11px }
  .btn { background:var(--panel); color:var(--ink); border:1px solid var(--line);
         border-radius:6px; padding:6px 10px; cursor:pointer; margin:4px 4px 0 0 }
  .btn:hover { border-color:var(--accent); color:var(--accent) }
  #stage { display:flex; flex-direction:column; min-width:0; height:100vh; position:relative }
  canvas#c { display:block; width:100%; flex:1; min-height:0; cursor:grab }
  canvas:active { cursor:grabbing }
  #info { margin-top:10px; padding:10px; background:#f8fafc; border:1px solid var(--line); border-radius:6px; max-height:38vh; overflow:auto }
  #info div { margin:3px 0; overflow-wrap:anywhere }
  .legend { display:flex; gap:10px; flex-wrap:wrap; font-size:11px; padding:8px 12px;
            background:var(--panel); border-bottom:1px solid var(--line) }
  .dot { display:inline-block; width:9px; height:9px; border-radius:50%; margin-right:4px }

  #mini { position:absolute; right:12px; bottom:12px; width:190px; height:120px;
          background:rgba(255,255,255,.92); border:1px solid var(--line); border-radius:6px }
</style>
</head>
<body>
<div id="app">
  <aside>
    <h1>LORE / TOPOLOGY</h1>
    <div class="muted" id="hash"></div>
    <h2>Find</h2>
    <input id="q" type="search" placeholder="unit, file, package...">
    <div class="muted" style="margin-top:4px">/ focuses · Esc clears · F fits · C collapses</div>
    <h2>Show</h2>
    <label><input type="checkbox" data-kind="Calls" checked> Calls edges</label>
    <label><input type="checkbox" data-kind="contains" checked> containment tree</label>
    <label><input type="checkbox" data-kind="package" checked> package deps</label>
    <label><input type="checkbox" data-basis="exact" checked> <span style="color:var(--exact)">exact</span></label>
    <label><input type="checkbox" data-basis="inferred" checked> <span style="color:var(--inferred)">inferred</span></label>
    <label><input type="checkbox" data-basis="heuristic" checked> <span style="color:var(--heuristic)">heuristic</span></label>
    <label><input type="checkbox" id="ghosts" checked> <span style="color:var(--ghost)">refused / no-candidate calls</span></label>
    <h2>View</h2>
    <button class="btn" id="fit">Fit</button>
    <button class="btn" id="expand">Expand all</button>
    <button class="btn" id="collapse">Collapse units</button>
    <button class="btn" id="theme">Dark</button>
    <h2>Selected</h2>
    <div id="info"><div class="muted">click a node or edge to explain it</div></div>
  </aside>
  <div id="stage">
    <div class="legend">
      <span><i class="dot" style="background:var(--pkg)"></i>package</span>
      <span><i class="dot" style="background:var(--file)"></i>file</span>
      <span><i class="dot" style="background:var(--unit)"></i>unit</span>
      <span><i class="dot" style="background:var(--exact)"></i>exact</span>
      <span><i class="dot" style="background:var(--inferred)"></i>inferred</span>
      <span><i class="dot" style="background:var(--heuristic)"></i>heuristic</span>
      <span><i class="dot" style="background:var(--ghost)"></i>absent decision</span>
    </div>
    <canvas id="c"></canvas>
    <canvas id="mini"></canvas>
  </div>
</div>
<script id="lore-data" type="application/json">__LORE_DATA__</script>
<script>
(function () {
  "use strict";
  var data = JSON.parse(document.getElementById('lore-data').textContent);
  document.getElementById('hash').textContent = data.graph_hash.slice(0, 12) +
    ' / ' + data.calls_edges + ' calls';
  var canvas = document.getElementById('c'), ctx = canvas.getContext('2d');
  var mini = document.getElementById('mini'), mctx = mini.getContext('2d');
  var scale = 0.62, ox = 0, oy = 0, selected = null, hover = null;
  var nodeById = {}, children = {};
  data.nodes.forEach(function (n) { nodeById[n.id] = n; });
  data.nodes.forEach(function (n) {
    if (n.parent) { (children[n.parent] = children[n.parent] || []).push(n.id); }
  });
  var expanded = {}, query = '', kinds = {Calls:true, contains:true, package:true};
  var basis = {exact:true, inferred:true, heuristic:true}, showGhosts = true;

  function visible(n) {
    if (n.depth <= 1) return true;
    if (n.depth === 2) {
      var pkg = nodeById[n.parent];
      return !!(pkg && expanded[pkg.id]);
    }
    var file = nodeById[n.parent];
    var pkg = file ? nodeById[file.parent] : null;
    return !!(file && pkg && expanded[file.id] && expanded[pkg.id]);
  }
  function matches(n) {
    if (!query) return true;
    var q = query.toLowerCase();
    return (n.label + ' ' + n.file + ' ' + n.id + ' ' + n.kind).toLowerCase().indexOf(q) >= 0;
  }
  function resize() {
    var r = canvas.getBoundingClientRect(), dpr = window.devicePixelRatio || 1;
    canvas.width = Math.floor(r.width * dpr); canvas.height = Math.floor(r.height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0); draw();
  }
  function sPt(x, y) {
    var r = canvas.getBoundingClientRect();
    return [r.width/2 + (x - 570) * scale + ox, r.height/2 + (y - 700) * scale + oy];
  }
  function colorFor(b) {
    return b === 'exact' ? '#15803d' : b === 'inferred' ? '#1d4ed8' :
           b === 'heuristic' ? '#b45309' : '#94a3b8';
  }
  var crop = function (p, r) { return p[0] > -40 && p[0] < r.width + 40 && p[1] > -40 && p[1] < r.height + 40; };
  function fitTo(list) {
    if (!list || !list.length) return;
    var r = canvas.getBoundingClientRect();
    var xs = list.map(function (n) { return n.x; }), ys = list.map(function (n) { return n.y; });
    var minX = Math.min.apply(null, xs), maxX = Math.max.apply(null, xs);
    var minY = Math.min.apply(null, ys), maxY = Math.max.apply(null, ys);
    var sx = (r.width - 60) / Math.max(1, maxX - minX);
    var sy = (r.height - 60) / Math.max(1, maxY - minY);
    scale = Math.min(2.2, Math.max(0.12, Math.min(sx, sy)));
    var cx = (minX + maxX) / 2, cy = (minY + maxY) / 2;
    ox = -(cx - 570) * scale;
    oy = -(cy - 700) * scale;
    draw();
  }
  function visibleNodes() { return data.nodes.filter(visible); }
  function fitVisible() { fitTo(visibleNodes()); }
  function drawTree() {
    var r = canvas.getBoundingClientRect();
    data.edges.forEach(function (e) {
      if (!kinds[e.kind]) return;
      if (e.kind === 'Calls' && !basis[e.basis]) return;
      var a = nodeById[e.from], b = nodeById[e.to];
      if (!a || !b || !visible(a) || !visible(b)) return;
      if (!matches(a) && !matches(b)) return;
      var p = sPt(a.x, a.y), q = sPt(b.x, b.y);
      if (!crop(p, r) && !crop(q, r)) return;
      var related = selected && (selected === e.from || selected === e.to);
      ctx.globalAlpha = related ? 1 : (e.kind === 'contains' ? 0.35 : 0.55);
      ctx.strokeStyle = e.kind === 'contains' ? '#cbd5e1' :
                        e.kind === 'package' ? '#a78bfa' : colorFor(e.basis);
      ctx.lineWidth = related ? 2.4 : (e.kind === 'contains' ? 1 : 1.3);
      ctx.setLineDash(e.basis === 'heuristic' ? [5, 4] : []);
      ctx.beginPath(); ctx.moveTo(p[0], p[1]);
      var mx = (p[0] + q[0]) / 2;
      ctx.bezierCurveTo(mx, p[1], mx, q[1], q[0], q[1]); ctx.stroke();
      ctx.setLineDash([]); ctx.globalAlpha = 1;
      if (e.count > 1 && scale > 0.8) {
        ctx.fillStyle = '#64748b'; ctx.fillText('x' + e.count, mx, (p[1]+q[1])/2);
      }
    });
  }
  function drawGhosts() {
    if (!showGhosts) return;
    var r = canvas.getBoundingClientRect();
    data.nodes.forEach(function (n) {
      if (n.depth !== 2 || !n.ghost_count || !visible(n)) return;
      var p = sPt(n.x + 18, n.y);
      if (!crop(p, r)) return;
      ctx.fillStyle = '#dc2626'; ctx.globalAlpha = 0.85;
      ctx.beginPath(); ctx.arc(p[0], p[1], 5, 0, Math.PI*2); ctx.fill();
      ctx.fillStyle = '#fff'; ctx.font = '9px monospace';
      ctx.fillText(String(n.ghost_count), p[0]-3, p[1]+3);
      ctx.globalAlpha = 1;
    });
  }
  function drawNodes() {
    var r = canvas.getBoundingClientRect();
    data.nodes.forEach(function (n) {
      if (!visible(n)) return;
      var p = sPt(n.x, n.y); if (!crop(p, r)) return;
      var dim = query && !matches(n) && !(hover === n.id) && !(selected === n.id);
      var rad = n.depth === 0 ? 11 : n.depth === 1 ? 9 : n.depth === 2 ? 6 : 3.6;
      var col = n.depth === 0 ? '#16213b' : n.depth === 1 ? '#6d28d9' :
                n.depth === 2 ? '#0f766e' : '#334155';
      if (selected === n.id || hover === n.id) { col = '#b45309'; rad += 2; }
      ctx.globalAlpha = dim ? 0.22 : 1;
      ctx.fillStyle = col;
      ctx.beginPath(); ctx.arc(p[0], p[1], rad, 0, Math.PI*2); ctx.fill();
      if (n.depth <= 2 || scale > 1.1) {
        ctx.fillStyle = dim ? '#94a3b8' : '#16213b';
        var label = n.depth === 2
          ? n.label + '  (' + n.unit_count + ')' : n.label;
        ctx.fillText(label, p[0] + rad + 5, p[1] + 4);
      }
      if (n.depth < 3 && children[n.id] && !expanded[n.id]) {
        ctx.fillStyle = '#2563eb';
        ctx.fillText('▸ ' + children[n.id].length, p[0] - 8, p[1] - rad - 3);
      }
      ctx.globalAlpha = 1;
    });
  }
  function drawMini() {
    var w = mini.width = 190, h = mini.height = 120;
    mctx.clearRect(0,0,w,h); mctx.fillStyle='#fff'; mctx.fillRect(0,0,w,h);
    var minX=0,maxX=1140,minY=0,maxY=1400;
    function mp(x,y){ return [10 + (x-minX)/(maxX-minX)*(w-20), 10 + (y-minY)/(maxY-minY)*(h-20)]; }
    data.nodes.forEach(function(n){
      if (n.depth > 2) return;
      var p=mp(n.x,n.y);
      mctx.fillStyle = n.depth===0?'#16213b':n.depth===1?'#6d28d9':'#0f766e';
      mctx.beginPath(); mctx.arc(p[0],p[1], n.depth===2?1.4:2.4, 0, Math.PI*2); mctx.fill();
    });
  }
  function draw() { drawTree(); drawGhosts(); drawNodes(); drawMini(); }
  function hit(mx,my) {
    var best=null,bestD=16;
    data.nodes.forEach(function(n){
      if (!visible(n)) return;
      var p=sPt(n.x,n.y), d=Math.hypot(p[0]-mx,p[1]-my);
      if (d<bestD){bestD=d;best=n.id;}
    });
    return best;
  }
  function esc(s){ return String(s).replace(/[&<>"]/g,function(c){return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c];}); }
  function ancestors(id){ var out=[], n=nodeById[id]; while(n && n.parent){ out.push(n.parent); n=nodeById[n.parent]; } return out; }
  function info(id) {
    var el=document.getElementById('info');
    if(!id){ el.innerHTML='<div class="muted">click a node or edge to explain it</div>'; return; }
    var n=nodeById[id];
    if(!n){ el.innerHTML='<div class="muted">edge selected</div>'; return; }
    var html='<div><b>'+esc(n.label)+'</b></div><div class="muted">'+esc(n.kind)+' / '+esc(n.file||'-')+'</div>'+
      '<div><span class="pill">'+n.unit_count+' units</span><span class="pill">'+n.ghost_count+' absent</span></div>';
    var fam={}; fam[id]=1; (children[id]||[]).forEach(function(c){fam[c]=1;});
    var rows=data.evidence.filter(function(e){return fam[e.from]||fam[e.to];}).slice(0,14);
    rows.forEach(function(e){
      html+='<div><span class="pill">'+esc(e.decision)+'</span>'+esc(e.callee)+
        ' <span class="muted">'+esc(e.resolution)+' / '+esc(e.fact_link)+'</span></div>';
      if(e.lookups&&e.lookups.length) html+='<div class="muted">'+e.lookups.map(function(l){
        return esc(l.tier)+'('+l.candidate_count+')'; }).join(' ')+'</div>';
    });
    el.innerHTML=html;
  }
  canvas.addEventListener('wheel',function(ev){
    ev.preventDefault();
    var r=canvas.getBoundingClientRect(), mx=ev.clientX-r.left, my=ev.clientY-r.top;
    var bx=(mx-r.width/2-ox)/scale, by=(my-r.height/2-oy)/scale;
    scale=Math.min(3,Math.max(0.12,scale*(ev.deltaY>0?0.9:1.11)));
    ox=mx-r.width/2-bx*scale; oy=my-r.height/2-by*scale; draw();
  },{passive:false});
  var dragging=false,last=null,moved=false;
  canvas.addEventListener('mousedown',function(e){dragging=true;moved=false;last=[e.clientX,e.clientY];});
  window.addEventListener('mouseup',function(){dragging=false;});
  canvas.addEventListener('mousemove',function(e){
    var r=canvas.getBoundingClientRect(), mx=e.clientX-r.left, my=e.clientY-r.top;
    if(dragging&&last){ ox+=e.clientX-last[0]; oy+=e.clientY-last[1]; last=[e.clientX,e.clientY]; moved=true; draw(); return; }
    var h=hit(mx,my); if(h!==hover){hover=h;draw();}
  });
  canvas.addEventListener('click',function(e){
    if(moved) return;
    var r=canvas.getBoundingClientRect(), id=hit(e.clientX-r.left,e.clientY-r.top);
    if(id && (children[id]||[]).length){
      expanded[id]=!expanded[id];
      var scope=[nodeById[id]].concat((children[id]||[]).map(function(c){return nodeById[c];}));
      fitTo(scope);
    }
    selected=id; info(id); draw();
  });
  document.getElementById('q').addEventListener('input',function(e){
    query=e.target.value;
    if(query){
      var hits=data.nodes.filter(matches);
      hits.forEach(function(n){ ancestors(n.id).forEach(function(a){expanded[a]=true;}); });
      fitTo(hits.length ? hits : visibleNodes());
    } else { fitVisible(); }
    draw();
  });
  document.querySelectorAll('[data-kind]').forEach(function(cb){ cb.addEventListener('change',function(){kinds[cb.dataset.kind]=cb.checked;draw();}); });
  document.querySelectorAll('[data-basis]').forEach(function(cb){ cb.addEventListener('change',function(){basis[cb.dataset.basis]=cb.checked;draw();}); });
  document.getElementById('ghosts').addEventListener('change',function(e){showGhosts=e.target.checked;draw();});
  function fit(){ fitVisible(); }
  document.getElementById('fit').addEventListener('click',fit);
  document.getElementById('expand').addEventListener('click',function(){
    data.nodes.forEach(function(n){ if(children[n.id]) expanded[n.id]=true; }); fitVisible(); });
  document.getElementById('collapse').addEventListener('click',function(){
    expanded={}; fitVisible(); });
  document.getElementById('theme').addEventListener('click',function(){
    document.documentElement.style.setProperty('--bg','#0b1020');
    document.documentElement.style.setProperty('--panel','#121a33');
    document.documentElement.style.setProperty('--ink','#e6ecff');
    document.documentElement.style.setProperty('--dim','#8a97c7');
    document.documentElement.style.setProperty('--line','#26325c');
    draw(); });
  document.addEventListener('keydown',function(e){
    if(e.key==='/' && document.activeElement!==document.getElementById('q')){e.preventDefault();document.getElementById('q').focus();}
    if(e.key==='Escape'){ query=''; document.getElementById('q').value=''; selected=null; info(null); draw(); }
    if(e.key==='f'||e.key==='F'){ fit(); }
    if(e.key==='c'||e.key==='C'){ expanded={}; draw(); }
  });
  window.addEventListener('resize',function(){ resize(); fitVisible(); });
  resize();
  fitVisible();
})();
</script>
</body>
</html>
"##;

pub(crate) fn render(snapshot: &Value) -> Result<String, CliError> {
    let data = projection(snapshot)?;
    let json = serde_json::to_string(&data)
        .map_err(|e| CliError::Json("topology projection".into(), e.to_string()))?;
    let safe = json.replace('<', "\\u003c");
    Ok(HTML_TEMPLATE.replace("__LORE_DATA__", &safe))
}

pub(crate) fn run_topology(
    path: &std::path::Path,
    out: Option<&std::path::Path>,
    serve: bool,
) -> Result<(), CliError> {
    let text = std::fs::read_to_string(path)?;
    let snapshot: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let html = render(&snapshot)?;
    let target = out.unwrap_or(std::path::Path::new("topology.html"));
    std::fs::write(target, html.as_bytes())?;
    println!("{}", target.display());
    if serve {
        // Local-only GUI mode: one command opens the interactive viewer in a
        // browser. The server never reads files and never writes back.
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:8765")?;
        println!("interactive viewer: http://127.0.0.1:8765/");
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let mut buf = [0u8; 1024];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                html.len(),
                html
            );
            let _ = stream.write_all(response.as_bytes());
        }
    }
    Ok(())
}
