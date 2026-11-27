//! Read-only topology projection: scan JSON -> self-contained HTML viewer.
//!
//! This module never modifies the snapshot, the graph, or any contract. It
//! derives a display projection from the existing JSON side tables and computes
//! deterministic positions in Rust so the rendered picture is reproducible.
//! JavaScript in the emitted file only draws; it never computes layout.

use std::collections::{BTreeMap, BTreeSet};

use serde::Serialize;
use serde_json::Value;

use crate::error::CliError;

#[derive(Serialize)]
struct ViewNode {
    id: String,
    label: String,
    layer: u8,
    kind: String,
    file: String,
    x: f64,
    y: f64,
}

#[derive(Serialize)]
struct ViewEdge {
    from: String,
    to: String,
    kind: String,
    basis: String,
    label: String,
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

fn fnv(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100_0000_01b3);
    }
    h
}

fn phase(graph_hash: &str) -> f64 {
    let seed = u64::from_str_radix(graph_hash.get(..16).unwrap_or("0"), 16).unwrap_or(0);
    (seed % 6283) as f64 / 1000.0
}

fn place(layer: u8, ids: &[String], graph_hash: &str) -> Vec<ViewNode> {
    let n = ids.len().max(1);
    let radius = 250.0 + layer as f64 * 300.0;
    let base = phase(graph_hash);
    ids.iter()
        .enumerate()
        .map(|(i, id)| {
            let angle = (i as f64 / n as f64) * std::f64::consts::TAU + base;
            let jitter_x = ((fnv(id.as_bytes()) % 41) as f64) - 20.0;
            let jitter_y = ((fnv(format!("{id}:y").as_bytes()) % 41) as f64) - 20.0;
            ViewNode {
                id: id.clone(),
                label: id.rsplit("::").next().unwrap_or(id).to_string(),
                layer,
                kind: String::new(),
                file: String::new(),
                x: 700.0 + angle.cos() * radius + jitter_x,
                y: 700.0 + angle.sin() * radius + jitter_y,
            }
        })
        .collect()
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

    // Layer 0: packages. Layer 1: files. Layer 2: units.
    let mut package_ids: BTreeSet<String> = BTreeSet::new();
    if let Some(pkgs) = snapshot.get("packages").and_then(Value::as_array) {
        for p in pkgs.iter().filter_map(Value::as_str) {
            package_ids.insert(format!("pkg:{p}"));
        }
    }
    let mut file_ids: BTreeSet<String> = BTreeSet::new();
    for u in units {
        if let Some(f) = field_str(u, "file_path") {
            file_ids.insert(format!("file:{f}"));
        }
    }
    let mut unit_ids: BTreeSet<String> = BTreeSet::new();
    for u in units {
        if let Some(id) = field_str(u, "id") {
            unit_ids.insert(id.to_string());
        }
    }

    let mut nodes = place(0, &package_ids.into_iter().collect::<Vec<_>>(), &graph_hash);
    nodes.extend(place(1, &file_ids.into_iter().collect::<Vec<_>>(), &graph_hash));
    nodes.extend(place(2, &unit_ids.into_iter().collect::<Vec<_>>(), &graph_hash));

    // Fill labels/kinds/source files from the snapshot, deterministically.
    let mut by_id: BTreeMap<String, (String, String, String)> = BTreeMap::new();
    for u in units {
        let id = field_str(u, "id").unwrap_or("").to_string();
        let name = field_str(u, "name").unwrap_or("").to_string();
        let kind = field_str(u, "kind").unwrap_or("").to_string();
        let file = field_str(u, "file_path").unwrap_or("").to_string();
        by_id.insert(id, (name, kind, file));
    }
    for node in &mut nodes {
        if let Some((name, kind, file)) = by_id.get(&node.id) {
            node.label = name.clone();
            node.kind = kind.clone();
            node.file = file.clone();
        } else if let Some(rest) = node.id.strip_prefix("pkg:") {
            node.label = rest.to_string();
            node.kind = "package".into();
        } else if let Some(rest) = node.id.strip_prefix("file:") {
            node.label = rest.rsplit('/').next().unwrap_or(rest).to_string();
            node.kind = "file".into();
            node.file = rest.to_string();
        }
    }

    // Edges: package dependencies + evidenced Calls edges. `edges` in scan
    // JSON is a count, so graph edges are recovered from call_evidence.
    let mut edges = Vec::new();
    if let Some(pkg_edges) = snapshot.get("package_dependency_edges").and_then(Value::as_array) {
        for e in pkg_edges {
            let (Some(from), Some(to)) = (
                field_str(e, "from"),
                field_str(e, "to"),
            ) else { continue };
            edges.push(ViewEdge {
                from: format!("pkg:{from}"),
                to: format!("pkg:{to}"),
                kind: "package".into(),
                basis: "exact".into(),
                label: format!("{from} -> {to}"),
            });
        }
    }

    let mut evidence = Vec::new();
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
            let lookups = e
                .get("lookups")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .map(|l| ViewLookup {
                            tier: field_str(l, "tier").unwrap_or("").to_string(),
                            keys: l
                                .get("keys")
                                .and_then(Value::as_array)
                                .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
                                .unwrap_or_default(),
                            candidate_count: l.get("candidate_count").and_then(Value::as_u64).unwrap_or(0) as usize,
                            matched: l.get("matched").and_then(Value::as_bool).unwrap_or(false),
                        })
                        .collect()
                })
                .unwrap_or_default();
            if e.get("edge_added").and_then(Value::as_bool).unwrap_or(false) {
                if let Some(to) = &to {
                    edges.push(ViewEdge {
                        from: from.clone(),
                        to: to.clone(),
                        kind: "Calls".into(),
                        basis: resolution.clone(),
                        label: callee.clone(),
                    });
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
    // A stable order makes the embedded JSON byte-identical across runs.
    edges.sort_by(|a, b| {
        (&a.kind, &a.from, &a.to, &a.label).cmp(&(&b.kind, &b.from, &b.to, &b.label))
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
  :root { --bg:#0b1020; --panel:#121a33; --fg:#e6ecff; --dim:#8a97c7;
          --exact:#4ade80; --inferred:#60a5fa; --heuristic:#fbbf24;
          --refused:#f87171; --package:#a78bfa; --file:#94a3b8; }
  * { box-sizing:border-box }
  body { margin:0; background:var(--bg); color:var(--fg);
         font:13px/1.5 ui-monospace,SFMono-Regular,Consolas,monospace }
  #app { display:grid; grid-template-columns:280px 1fr; height:100vh }
  aside { background:var(--panel); padding:14px; overflow:auto; border-right:1px solid #26325c }
  h1 { font-size:15px; margin:0 0 10px; letter-spacing:.08em }
  h2 { font-size:12px; color:var(--dim); margin:16px 0 6px; text-transform:uppercase }
  input[type=search] { width:100%; padding:7px; background:#0a1229; color:var(--fg);
                       border:1px solid #2b3a6b; border-radius:4px }
  label { display:block; margin:3px 0; cursor:pointer }
  canvas { display:block; width:100%; height:100%; cursor:grab }
  canvas:active { cursor:grabbing }
  .pill { display:inline-block; padding:1px 6px; border-radius:8px; margin:2px 2px 2px 0;
          background:#223060; font-size:11px }
  .muted { color:var(--dim) }
  #info { margin-top:10px; padding:8px; background:#0a1229; border:1px solid #2b3a6b; border-radius:4px }
  #info div { margin:2px 0; overflow-wrap:anywhere }
  button { background:#26325c; color:var(--fg); border:1px solid #3b4a80; border-radius:4px;
           padding:5px 8px; cursor:pointer; margin-top:8px }
</style>
</head>
<body>
<div id="app">
  <aside>
    <h1>LORE / TOPOLOGY</h1>
    <div class="muted" id="hash"></div>
    <h2>Search</h2>
    <input id="q" type="search" placeholder="unit, file, callee...">
    <h2>Layers</h2>
    <label><input type="checkbox" data-layer="0" checked> packages</label>
    <label><input type="checkbox" data-layer="1" checked> files</label>
    <label><input type="checkbox" data-layer="2" checked> units</label>
    <h2>Edge basis</h2>
    <label><input type="checkbox" data-basis="exact" checked> <span style="color:var(--exact)">exact</span></label>
    <label><input type="checkbox" data-basis="inferred" checked> <span style="color:var(--inferred)">inferred</span></label>
    <label><input type="checkbox" data-basis="heuristic" checked> <span style="color:var(--heuristic)">heuristic</span></label>
    <label><input type="checkbox" id="ghosts" checked> <span style="color:var(--refused)">refused / absent decisions</span></label>
    <h2>Selected</h2>
    <div id="info"><div class="muted">click a node or edge</div></div>
    <button id="reset">reset view</button>
  </aside>
  <canvas id="c"></canvas>
</div>
<script id="lore-data" type="application/json">__LORE_DATA__</script>
<script>
(function () {
  "use strict";
  var data = JSON.parse(document.getElementById('lore-data').textContent);
  document.getElementById('hash').textContent = data.graph_hash.slice(0, 12) +
    ' / ' + data.calls_edges + ' calls';
  var canvas = document.getElementById('c');
  var ctx = canvas.getContext('2d');
  var scale = 0.55, ox = 0, oy = 0, selected = null, hover = null;
  var nodeById = {};
  data.nodes.forEach(function (n) { nodeById[n.id] = n; });
  var query = '', layers = {0:true,1:true,2:true};
  var basis = {exact:true, inferred:true, heuristic:true};
  var showGhosts = true;

  function resize() {
    var r = canvas.getBoundingClientRect();
    var dpr = window.devicePixelRatio || 1;
    canvas.width = Math.floor(r.width * dpr);
    canvas.height = Math.floor(r.height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    draw();
  }
  function worldToScreen(x, y) {
    var r = canvas.getBoundingClientRect();
    return [r.width/2 + (x - 700) * scale + ox, r.height/2 + (y - 700) * scale + oy];
  }
  function visible(n) {
    if (!layers[n.layer]) return false;
    if (!query) return true;
    var q = query.toLowerCase();
    return (n.label + ' ' + n.file + ' ' + n.id).toLowerCase().indexOf(q) >= 0;
  }
  function colorFor(b) {
    if (b === 'exact') return '#4ade80';
    if (b === 'inferred') return '#60a5fa';
    if (b === 'heuristic') return '#fbbf24';
    return '#64748b';
  }
  function draw() {
    var r = canvas.getBoundingClientRect();
    ctx.clearRect(0, 0, r.width, r.height);
    ctx.fillStyle = '#0b1020';
    ctx.fillRect(0, 0, r.width, r.height);
    ctx.lineWidth = 1;
    data.edges.forEach(function (e) {
      var a = nodeById[e.from], b = nodeById[e.to];
      if (!a || !b || !visible(a) || !visible(b)) return;
      if (e.kind === 'Calls' && !basis[e.basis]) return;
      var p = worldToScreen(a.x, a.y), q = worldToScreen(b.x, b.y);
      ctx.strokeStyle = e.kind === 'package' ? '#3b4a80' : colorFor(e.basis);
      ctx.globalAlpha = (selected && (selected === e.from || selected === e.to)) ? 1 : 0.42;
      ctx.setLineDash(e.basis === 'heuristic' ? [5, 4] : []);
      ctx.beginPath(); ctx.moveTo(p[0], p[1]); ctx.lineTo(q[0], q[1]); ctx.stroke();
      ctx.setLineDash([]); ctx.globalAlpha = 1;
    });
    if (showGhosts) {
      data.evidence.forEach(function (ev) {
        if (ev.decision === 'edge') return;
        var a = nodeById[ev.from];
        if (!a || !visible(a)) return;
        var p = worldToScreen(a.x, a.y);
        ctx.fillStyle = '#f87171';
        ctx.globalAlpha = 0.65;
        ctx.beginPath(); ctx.arc(p[0], p[1], 2.2, 0, Math.PI * 2); ctx.fill();
        ctx.globalAlpha = 1;
      });
    }
    data.nodes.forEach(function (n) {
      if (!visible(n)) return;
      var p = worldToScreen(n.x, n.y);
      var rad = n.layer === 0 ? 9 : n.layer === 1 ? 6 : 3.4;
      ctx.fillStyle = n.layer === 0 ? '#a78bfa' : n.layer === 1 ? '#94a3b8' : '#e6ecff';
      if (selected === n.id || hover === n.id) { ctx.fillStyle = '#fbbf24'; rad += 2; }
      ctx.beginPath(); ctx.arc(p[0], p[1], rad, 0, Math.PI * 2); ctx.fill();
      if (scale > 0.75 || n.layer === 0) {
        ctx.fillStyle = '#c7d2fe';
        ctx.fillText(n.label, p[0] + rad + 3, p[1] + 3);
      }
    });
  }
  function hit(mx, my) {
    var best = null, bestD = 14;
    data.nodes.forEach(function (n) {
      if (!visible(n)) return;
      var p = worldToScreen(n.x, n.y);
      var d = Math.hypot(p[0] - mx, p[1] - my);
      if (d < bestD) { bestD = d; best = n.id; }
    });
    return best;
  }
  function info(id) {
    var el = document.getElementById('info');
    var n = nodeById[id];
    if (!n) { el.innerHTML = '<div class="muted">click a node</div>'; return; }
    var html = '<div><b>' + escapeHtml(n.label) + '</b></div>' +
      '<div class="muted">' + escapeHtml(n.kind) + ' / ' + escapeHtml(n.file || '-') + '</div>';
    var rows = data.evidence.filter(function (e) { return e.from === id || e.to === id; }).slice(0, 12);
    rows.forEach(function (e) {
      html += '<div><span class="pill">' + escapeHtml(e.decision) + '</span>' +
        escapeHtml(e.callee) + ' <span class="muted">' +
        escapeHtml(e.resolution) + ' / ' + escapeHtml(e.fact_link) + '</span></div>';
      if (e.lookups && e.lookups.length) {
        html += '<div class="muted">' + e.lookups.map(function (l) {
          return escapeHtml(l.tier) + '(' + l.candidate_count + ')';
        }).join(' ') + '</div>';
      }
    });
    el.innerHTML = html;
  }
  function escapeHtml(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c];
    });
  }
  canvas.addEventListener('wheel', function (ev) {
    ev.preventDefault();
    var r = canvas.getBoundingClientRect();
    var mx = ev.clientX - r.left, my = ev.clientY - r.top;
    var before = [(mx - r.width/2 - ox) / scale, (my - r.height/2 - oy) / scale];
    scale = Math.min(3, Math.max(0.12, scale * (ev.deltaY > 0 ? 0.9 : 1.11)));
    ox = mx - r.width/2 - before[0] * scale;
    oy = my - r.height/2 - before[1] * scale;
    draw();
  }, {passive:false});
  var dragging = false, last = null;
  canvas.addEventListener('mousedown', function (e) { dragging = true; last = [e.clientX, e.clientY]; });
  window.addEventListener('mouseup', function () { dragging = false; });
  canvas.addEventListener('mousemove', function (e) {
    var r = canvas.getBoundingClientRect();
    var mx = e.clientX - r.left, my = e.clientY - r.top;
    if (dragging && last) {
      ox += e.clientX - last[0]; oy += e.clientY - last[1];
      last = [e.clientX, e.clientY]; draw(); return;
    }
    var h = hit(mx, my);
    if (h !== hover) { hover = h; draw(); }
  });
  canvas.addEventListener('click', function (e) {
    var r = canvas.getBoundingClientRect();
    selected = hit(e.clientX - r.left, e.clientY - r.top);
    info(selected);
    draw();
  });
  document.getElementById('q').addEventListener('input', function (e) {
    query = e.target.value; draw();
  });
  document.querySelectorAll('[data-layer]').forEach(function (cb) {
    cb.addEventListener('change', function () { layers[cb.dataset.layer] = cb.checked; draw(); });
  });
  document.querySelectorAll('[data-basis]').forEach(function (cb) {
    cb.addEventListener('change', function () { basis[cb.dataset.basis] = cb.checked; draw(); });
  });
  document.getElementById('ghosts').addEventListener('change', function (e) {
    showGhosts = e.target.checked; draw();
  });
  document.getElementById('reset').addEventListener('click', function () {
    scale = 0.55; ox = 0; oy = 0; selected = null; info(null); draw();
  });
  window.addEventListener('resize', resize);
  resize();
})();
</script>
</body>
</html>
"##;

/// Render a snapshot into a self-contained HTML string.
pub(crate) fn render(snapshot: &Value) -> Result<String, CliError> {
    let data = projection(snapshot)?;
    let json = serde_json::to_string(&data)
        .map_err(|e| CliError::Json("topology projection".into(), e.to_string()))?;
    // A JSON string may contain `</script>` only if a source identifier did;
    // escape `<` so it can never terminate the embedded script block.
    let safe = json.replace('<', "\\u003c");
    Ok(HTML_TEMPLATE.replace("__LORE_DATA__", &safe))
}

pub(crate) fn run_topology(path: &std::path::Path, out: Option<&std::path::Path>) -> Result<(), CliError> {
    let text = std::fs::read_to_string(path)?;
    let snapshot: Value = serde_json::from_str(&text)
        .map_err(|e| CliError::Json(path.to_string_lossy().to_string(), e.to_string()))?;
    let html = render(&snapshot)?;
    let target = out.unwrap_or(std::path::Path::new("topology.html"));
    std::fs::write(target, html)?;
    println!("{}", target.display());
    Ok(())
}
