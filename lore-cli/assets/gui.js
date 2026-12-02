(function(){
  "use strict";
  var graph=new graphology.Graph({type:"directed",multi:true});
  var renderer=null,data=null,selected=null,basis={exact:true,inferred:true,heuristic:true};
  var ptA=null,ptB=null,query="",hoverNode=null,layoutMode="tree",neighbors={},focusMode=null;
  var COLOR={exact:"#4ade80",inferred:"#60a5fa",heuristic:"#fbbf24"};
  function hash(s){var h=2166136261;for(var i=0;i<s.length;i++){h^=s.charCodeAt(i);h=Math.imul(h,16777619);}return h>>>0;}
  function esc(s){return String(s).replace(/[&<>"]/g,function(c){return {'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;'}[c];});}
  function stat(k,v){return '<div class="stat"><span>'+k+'</span><b>'+esc(v)+'</b></div>';}

  function build(p){
    data=p; graph.clear();
    var ns=p.nodes||[],es=p.edges||[],n=Math.max(1,ns.length);
    var hot={};
    (p.hotspots||[]).forEach(function(h){hot[h.name+"@"+h.file_path]=h.hotness;});
    ns.forEach(function(node,i){
      var h=hash(node.id),a=(i/n)*Math.PI*2,r=90+(h%65);
      var hotness=hot[node.label+"@"+node.file]||0;
      var ghost=node.ghost||0;
      var base=node.size||4;
      var size=base+Math.min(7,(node.degree||0)/2)+(hotness?4:0);
      var col={root:"#e2e8f0",file:"#2dd4bf",module:"#a78bfa",trait:"#e879f9",
        impl:"#818cf8",struct:"#38bdf8",enum:"#38bdf8",function:"#94a3b8",method:"#64748b"}[node.kind]||"#94a3b8";
      if(hotness)col="#fbbf24";
      graph.addNode(node.id,{
        label:node.label+(hotness?" *":""),
        x:Math.cos(a)*r+((h%19)-9), y:Math.sin(a)*r+(((h>>5)%19)-9),
        size:size,color:col,
        borderColor:ghost?"#fb7185":(hotness?"#fbbf24":"#1a2338"),
        borderWidth:ghost?2:(hotness?2:0),
        kind:node.kind,file:node.file,ghost:ghost,hotness:hotness,
        zIndex:node.depth===0?3:node.depth===1?2:node.depth===2?1:0
      });
    });
    es.forEach(function(e){
      if(!graph.hasNode(e.from)||!graph.hasNode(e.to)||!basis[e.resolution])return;
      graph.mergeDirectedEdgeWithKey(e.from+">"+e.to+">"+e.callee,e.from,e.to,{
        color:COLOR[e.resolution]||"#465675",size:1.2,type:"arrow",
        resolution:e.resolution,decision:e.decision,callee:e.callee,fact_link:e.fact_link,lookups:e.lookups||[]
      });
    });
    if(!renderer){
      renderer=new Sigma(graph,document.getElementById("sigma"),{
        renderEdgeLabels:true,labelRenderedSizeThreshold:8,
        edgeLabelFont:'8px ui-monospace, monospace',edgeLabelColor:'#7182a8',
        defaultEdgeColor:"#263658",defaultNodeColor:"#dce6ff",
        minCameraRatio:0.03,maxCameraRatio:10,allowInvalidContainer:true,
        nodeReducer:function(node,attrs){
          var res=Object.assign({},attrs),focus=hoverNode||selected;
          var visible=!focusMode||node===focusMode||neighbors[node];
          if(!visible){res.color="#101827";res.label="";res.size=1;}
          else if(focus&&node!==focus&&!neighbors[node]){res.color="#1a2338";res.label="";res.size=Math.max(1,attrs.size/2);}
          if(hoverNode===node||selected===node){res.color="#ffb547";res.size=attrs.size+2;}
          return res;
        },
        edgeReducer:function(edge,attrs){
          var res=Object.assign({},attrs),focus=hoverNode||selected,ex=graph.extremities(edge);
          var visible=!focusMode||ex[0]===focusMode||ex[1]===focusMode;
          if(!visible){res.color="#0d1424";res.size=0.3;res.label="";}
          else if(focus&&ex[0]!==focus&&ex[1]!==focus){res.color="#131c2e";res.size=0.5;res.label="";}
          return res;
        }
      });
      renderer.on("enterNode",function(e){hoverNode=e.node;recalcNeighbors();renderer.refresh();});
      renderer.on("leaveNode",function(){hoverNode=null;renderer.refresh();});
      renderer.on("clickNode",function(e){
        selected=e.node; recalcNeighbors(); inspect(); activateTab('evidence');
        fetch("/api/unit?id="+encodeURIComponent(selected)).then(function(r){return r.json();})
          .then(function(d){renderDossier(d);}).catch(function(){});
      });
      renderer.on("doubleClickNode",function(e){ focusMode=e.node; applyFocus(e.node); });
      renderer.on("clickEdge",function(e){
        var a=graph.getEdgeAttributes(e.edge),ex=graph.extremities(e.edge);
        openCall({from:ex[0],to:ex[1],callee:a.callee});
      });
      renderer.on("clickStage",function(){selected=null;neighbors={};inspect();
        document.getElementById("dossier").innerHTML='<div class="muted">select a node to open its dossier</div>';
        renderer.refresh();});
    renderer.setSetting("renderEdgeLabels",es.length<=1500);
    renderer.setSetting("labelRenderedSizeThreshold",es.length>1500?14:8);
    }else {
      // Automatic level of detail: edge labels are O(edges) text draws and
      // starve the main thread on large graphs. Keep geometry, drop text.
      renderer.setSetting("renderEdgeLabels",es.length<=1500);
      renderer.setSetting("labelRenderedSizeThreshold",es.length>1500?14:8);
      renderer.refresh();
    }
    if(renderer){
      if(layoutMode==="cluster")clusterLayout(); else applyLayout(layoutMode);
      fitBounds();
    }
    if(es.length>1500) document.getElementById("hud-status").innerHTML="LOD <b>"+es.length+" EDGES</b>";

    var pr=p.provenance||{},g=p.governance||{},rules=g.rules||{},pol=g.policy||{},drift=g.drift||{};
    document.getElementById("hash").textContent=(p.graph_hash||"").slice(0,18);
    document.getElementById("stats").innerHTML=
      stat("units",p.unit_count)+stat("calls",p.calls_edges)+
      stat("no basis",pr.edges_without_basis)+stat("heuristic",pr.heuristic_edges)+
      stat("absent",(p.absent||[]).length);
    document.getElementById("gate").innerHTML=
      stat("rules",rules.ok===true?"PASS":"CHECK")+stat("policy",pol.ok===true?"PASS":"CHECK")+
      stat("drift events",drift.event_count===undefined?"-":drift.event_count)+
      stat("failures",(rules.failures||[]).length+(pol.failures||[]).length);
    var contract=(pr.edges_without_basis===0);
    var chip=document.getElementById("chip-contract");
    chip.className="chip"+(contract?"":" bad");
    document.getElementById("hud-graph").innerHTML="GRAPH <b>"+(p.graph_hash||"").slice(0,10)+"</b> / "+p.calls_edges+" CALLS";
    renderProjectInfo(p); renderTopology(p,es); renderHotspots(p.hotspots||[]); renderHubs(es); loadNotes(); loadCaseMeta();
    var log=document.getElementById("timeline");
    if(log.children.length===1&&drift.events&&drift.events.length){
      drift.events.slice(-3).reverse().forEach(function(ev,idx){
        var row=document.createElement("div");row.className="row";
        row.innerHTML='<span class="badge inferred">DRIFT '+esc((ev.kind||"event")).toUpperCase()+'</span>'+
          '<div class="k">'+esc((ev.detail||ev.reason||"state changed").toString().slice(0,80))+'</div>';
        log.appendChild(row);
      });
      log.removeChild(log.firstChild);
    }
    var hasRs=(p.units||[]).some(function(u){return (u.file_path||"").endsWith(".rs");});
    var hasGo=(p.units||[]).some(function(u){return (u.file_path||"").endsWith(".go");});
    var frontend=hasRs&&hasGo?"mixed":hasGo?"go":"rust"; window.__loreFrontend=frontend;
        var fronts=(p.frontends&&p.frontends.length)?p.frontends.join(","):frontend;
    var roots=(p.project_roots||[]).length;
    if(!query)document.getElementById("ticker").textContent=
      "proof:"+(contract?"OK":"VIOLATION")+" | FRONTEND:"+fronts+" | roots:"+roots+" | "+p.unit_count+" units | "+p.calls_edges+" calls | "+(p.graph_hash||"").slice(0,12);
  }
  function recalcNeighbors(){
    neighbors={};var focus=hoverNode||selected;
    if(focus&&graph.hasNode(focus))graph.neighbors(focus).forEach(function(n){neighbors[n]=1;});
  }
  function applyFocus(id){
    if(!graph.hasNode(id))return;
    recalcNeighbors();
    var ring=graph.neighbors(id),n=Math.max(1,ring.length);
    graph.setNodeAttribute(id,"x",0); graph.setNodeAttribute(id,"y",0);
    graph.setNodeAttribute(id,"size",14);
    ring.forEach(function(nb,i){
      var a=(i/n)*Math.PI*2;
      var at=graph.getNodeAttributes(nb);
      graph.setNodeAttribute(nb,"x",Math.cos(a)*180);
      graph.setNodeAttribute(nb,"y",Math.sin(a)*180);
      graph.setNodeAttribute(nb,"size",Math.max(6,at.size||4));
    });
    renderer.refresh();
    renderer.getCamera().animate({x:0,y:0,ratio:1.1},{duration:400});
    document.getElementById("hud-status").innerHTML="FOCUS <b>"+ring.length+" neighbours</b>";
  }
  function clusterLayout(){
    // Group units around their file node: visual containment hulls without
    // computing geometry in JS beyond a deterministic polar placement.
    var files=graph.nodes().filter(function(id){return graph.getNodeAttributes(id).kind==="file";});
    var used={};
    files.forEach(function(f,i){
      var a=(i/Math.max(1,files.length))*Math.PI*2;
      var cx=Math.cos(a)*320, cy=Math.sin(a)*320;
      graph.setNodeAttribute(f,"x",cx); graph.setNodeAttribute(f,"y",cy);
      graph.setNodeAttribute(f,"size",9);
      var kids=(childrenFor(f)||[]);
      kids.forEach(function(k,j){
        var ka=(j/Math.max(1,kids.length))*Math.PI*2;
        graph.setNodeAttribute(k,"x",cx+Math.cos(ka)*70);
        graph.setNodeAttribute(k,"y",cy+Math.sin(ka)*70);
      });
    });
    renderer.refresh(); renderer.getCamera().animatedReset({duration:350});
  }
  function childrenFor(parent){return graph.neighbors(parent).filter(function(n){
    return graph.getNodeAttributes(n).kind!=="file";});}
  function applyLayout(mode){
    var counts=[0,0,0,0],idx=[0,0,0,0];
    function rank(kind){return kind==="file"?0:kind==="module"?1:
      (kind==="struct"||kind==="trait"||kind==="impl")?2:3;}
    graph.forEachNode(function(k,a){counts[rank(a.kind)]++;});
    var ids=graph.nodes(),n=Math.max(1,ids.length);
    ids.forEach(function(id,i){
      var a=graph.getNodeAttributes(id),r=rank(a.kind),h=hash(id);
      if(mode==="tree"){
        idx[r]++;
        // Grid inside each rank column: keeps the whole graph on one screen.
        var perCol=48;
        var col=Math.floor((idx[r]-1)/perCol);
        var row=(idx[r]-1)%perCol;
        graph.setNodeAttribute(id,"x",r*210-315+col*22);
        graph.setNodeAttribute(id,"y",(row-(perCol-1)/2)*18);
      }else{
        var ang=(i/n)*Math.PI*2,rad=90+(h%65);
        graph.setNodeAttribute(id,"x",Math.cos(ang)*rad+((h%19)-9));
        graph.setNodeAttribute(id,"y",Math.sin(ang)*rad+(((h>>5)%19)-9));
      }
    });
    renderer.refresh();
    renderer.getCamera().animatedReset({duration:300});
  }
  function loadCaseMeta(){
    fetch("/api/case").then(function(r){return r.json();}).then(function(c){
      var name=c.name||"case",root=c.root||"—",target=c.target||"all files";
      document.getElementById("casebar").innerHTML="PROJECT <b>"+esc(name)+"</b> · ROOT "+esc(root)+" · FILE "+esc(target)+" · FRONTEND <b>"+esc(window.__loreFrontend||"rust")+"</b>";
      document.getElementById("hud-graph").title=esc(root);
    }).catch(function(){});
  }
  function fitBounds(){
    if(!renderer||!graph.order)return;
    var ids=graph.nodes();
    var xs=ids.map(function(id){return graph.getNodeAttribute(id,"x");});
    var ys=ids.map(function(id){return graph.getNodeAttribute(id,"y");});
    var minX=Math.min.apply(null,xs),maxX=Math.max.apply(null,xs);
    var minY=Math.min.apply(null,ys),maxY=Math.max.apply(null,ys);
    var el=document.getElementById("sigma"),w=el.clientWidth||600,h=el.clientHeight||400;
    var rx=(w-50)/Math.max(1,maxX-minX), ry=(h-50)/Math.max(1,maxY-minY);
    var ratio=Math.max(0.04,Math.min(2.5,Math.min(rx,ry)));
    renderer.getCamera().animate({
      x:(minX+maxX)/2, y:(minY+maxY)/2, ratio:ratio
    },{duration:450});
  }
  function renderProjectInfo(p){
    var el=document.getElementById("project-info"); if(!el) return;
    var roots=p.project_roots||[], fronts=p.frontends||[], bc=p.build_context||{};
    var refusals={}, missing={};
    (p.edges||[]).concat(p.absent||[]).forEach(function(e){
      var r=e.resolution||""; if(r!=="refused") return;
      var k=e.refusal_code || (e.lookups||[]).map(function(l){return l.tier;}).filter(Boolean).join(",") || "refused";
      refusals[k]=(refusals[k]||0)+1;
      var m=e.missing_fact||""; if(m) missing[m]=(missing[m]||0)+1;
    });
    var h='';
    if(fronts.length) h+=row("frontends",fronts.join(", "));
    h+=row("roots",roots.length);
    roots.slice(0,8).forEach(function(r){
      h+='<div class="row"><span class="badge">'+esc(r.kind||"root")+'</span>'+esc(r.name||r.path||"")+
        '<div class="k">'+esc(r.path||"")+' / '+esc(r.source||"")+'</div></div>';
    });
    var bctx=[]; if(bc.goos)bctx.push("goos="+bc.goos); if(bc.goarch)bctx.push("goarch="+bc.goarch); if((bc.go_tags||[]).length)bctx.push("tags="+bc.go_tags.join(","));
    h+=row("build ctx",bctx.length?bctx.join(" "):"none");
    var rks=Object.keys(refusals).sort(function(a,b){return refusals[b]-refusals[a];});
    h+=row("refusal kinds",rks.length||0);
    rks.slice(0,6).forEach(function(k){ h+='<div class="row ghost" data-refusal-tier="'+esc(k)+'" style="cursor:pointer"><span class="badge ghost">refused</span>'+esc(k)+'<div class="k">'+refusals[k]+' cases</div></div>'; });
    var mks=Object.keys(missing).sort(function(a,b){return missing[b]-missing[a];});
    if(mks.length){ h+=row("missing facts",mks.length); mks.slice(0,4).forEach(function(k){ h+='<div class="row ghost"><span class="badge ghost">missing</span>'+esc(k)+'<div class="k">'+missing[k]+'</div></div>'; }); }
    el.innerHTML=h||'<div class="muted">no project data</div>';
  }
  function renderTopology(p,es){
    var kinds={},decisions={};
    (p.nodes||[]).forEach(function(n){kinds[n.kind]=(kinds[n.kind]||0)+1;});
    es.forEach(function(e){decisions[e.decision]=(decisions[e.decision]||0)+1;});
    (p.absent||[]).forEach(function(e){decisions[e.decision]=(decisions[e.decision]||0)+1;});
    function line(k,v){return '<div class="topo-line"><span>'+esc(k)+'</span><b>'+esc(v)+'</b></div>';}
    var top=Object.keys(kinds).sort(function(a,b){return kinds[b]-kinds[a];}).slice(0,4);
    var body=line("nodes",p.unit_count)+line("calls",p.calls_edges)+line("absent",(p.absent||[]).length)+
      line("hotspots",(p.hotspots||[]).length)+line("arch",(p.architecture_hash||"").slice(0,8));
    top.forEach(function(k){body+=line(k,kinds[k]);});
    Object.keys(decisions).sort().forEach(function(k){body+=line(k,decisions[k]);});
    document.getElementById("topo-body").innerHTML=body;
  }
  function renderHotspots(hs){
    document.getElementById("hotspots").innerHTML=hs.length?hs.slice(0,6).map(function(h){
      return '<div class="row warn"><span class="badge heuristic">'+Number(h.hotness||0).toFixed(1)+'</span>'+
        esc(h.name)+'<div class="k">'+esc(h.file_path)+'</div></div>';
    }).join(''):'<div class="muted">none</div>';
  }
  function renderHubs(es){
    var deg={};es.forEach(function(e){deg[e.from]=(deg[e.from]||0)+1;deg[e.to]=(deg[e.to]||0)+1;});
    var top=Object.keys(deg).sort(function(a,b){return deg[b]-deg[a];}).slice(0,7);
    document.getElementById("hubs").innerHTML=top.map(function(id){
      return '<div class="row"><span class="badge exact">'+deg[id]+'</span>'+esc(id.slice(0,12))+'</div>';
    }).join('')||'<div class="muted">no calls</div>';
  }
  var caseNotes={notes:[]};
  function saveNotes(){fetch("/api/case",{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify(caseNotes)});}
  function loadNotes(){
    fetch("/api/case").then(function(r){return r.json();}).then(function(c){
      caseNotes=c&&c.notes?c:{notes:[]};
      document.getElementById("notes").innerHTML=caseNotes.notes.length?caseNotes.notes.map(function(n){
        return '<div class="row hit"><span class="badge heuristic">'+esc(n.id.slice(0,8))+'</span>'+esc(n.text)+'</div>';
      }).join(''):'<div class="muted">no notes</div>';
    }).catch(function(){});
  }
  function lk(e){return e.lookups&&e.lookups.length?'<div class="k">'+e.lookups.map(function(l){
    return esc(l.tier)+'('+l.candidate_count+(l.matched?'*':'')+')';}).join(' ')+'</div>':'';}
  function renderDossier(d){
    var u=d.unit||{},h=d.history||{},w=d.why||{},c=d.calls||{},out="";
    function row(k,v){return '<div class="stat"><span>'+k+'</span><b>'+esc(v===undefined||v===null?"-":v)+'</b></div>';}
    out+='<div class="row hit"><b>'+esc(u.name||"unit")+'</b><div class="k">'+esc(u.kind||"")+' · '+esc(u.file_path||"")+'</div></div>';
    out+=row("full id",(u.id||"").slice(0,24));
    out+=row("file",u.file_path);
    out+=row("content",(u.content_hash||"").slice(0,16));
    out+='<div class="k" style="margin-top:6px">HISTORY</div>';
    out+=row("first seen",h.first_seen);
    out+=row("last seen",h.last_seen);
    out+=row("snapshots",h.snapshots);
    (h.events||[]).forEach(function(ev){
      out+='<div class="row"><span class="badge inferred">'+esc(ev.state||"seen")+'</span>'+esc(ev.name||ev.kind||"unit")+
        '<div class="k">'+esc(ev.file_path||"")+'</div></div>';
    });
    out+='<div class="k" style="margin-top:6px">WHY</div>';
    out+=row("path",w.path);
    out+=row("repo",w.repo);
    out+=row("commits",w.commit_count);
    (w.reasons||[]).slice(0,4).forEach(function(r){out+='<div class="row warn">'+esc(typeof r==="string"?r:(r.summary||r.kind||JSON.stringify(r)))+'</div>';});
    out+='<div class="k" style="margin-top:6px">CALL DECISIONS</div>';
    var dc=c.decision_counts||{};
    Object.keys(dc).forEach(function(k){out+=row(k,dc[k]);});
    (c.records||[]).slice(0,4).forEach(function(r){
      out+='<div class="row ghost"><span class="badge '+esc(r.resolution)+'">'+esc(r.decision)+'</span>'+esc(r.callee)+
        '<div class="k">'+esc(r.receiver||"")+' : '+esc(r.receiver_type||"")+' → '+esc(r.fact_link||"")+'</div></div>';
    });
    document.getElementById("dossier").innerHTML=out||'<div class="muted">no dossier</div>';
  }
  function openCall(d){
    var rec=null;
    if(d.absent){ rec=(data.absent||[]).find(function(e){return e.from===d.from&&e.callee===d.callee;}); }
    else { rec=(data.edges||[]).find(function(e){return e.from===d.from&&e.to===d.to&&e.callee===d.callee;}); }
    if(!rec) return;
    function kv(k,v){ return '<div class="stat"><span>'+k+'</span><b>'+esc(v===undefined||v===null||v===""?"-":JSON.stringify(v))+'</b></div>'; }
    var body='<div class="row hit"><span class="badge '+esc(rec.resolution)+'">'+esc(rec.decision)+'</span>'+esc(rec.callee)+'</div>';
    body+=kv("caller",rec.from)+kv("target",rec.to)+kv("resolution",rec.resolution)+kv("fact_link",rec.fact_link)+
      kv("refusal code",rec.refusal_code)+kv("missing fact",rec.missing_fact)+kv("explain",rec.explain)+
      kv("receiver",rec.receiver)+kv("receiver source",rec.receiver_source)+kv("receiver type",rec.receiver_type)+
      kv("crate source",rec.crate_source)+kv("edge added",rec.edge_added);
    body+='<div class="k" style="margin-top:6px">LOOKUPS</div>';
    (rec.lookups||[]).forEach(function(l){
      body+='<div class="row warn"><span class="badge heuristic">'+esc(l.tier)+'</span>'+
        '<div class="k">keys: '+esc((l.keys||[]).join(" | "))+'</div>'+
        '<div class="k">candidates: '+esc(l.candidate_count)+' · matched: '+esc(l.matched)+'</div></div>';
    });
    if((rec.candidates||[]).length) body+='<div class="k">candidates: '+esc((rec.candidates||[]).join(" | "))+'</div>';
    if((rec.proxy_candidates||[]).length) body+='<div class="k">proxy: '+esc(JSON.stringify(rec.proxy_candidates).slice(0,180))+'</div>';
    document.getElementById("callinfo").innerHTML=body;
    var focus=rec.to||rec.from;
    if(graph.hasNode(focus)){
      var a=graph.getNodeAttributes(focus);
      renderer.getCamera().animate({x:a.x,y:a.y,ratio:0.75},{duration:380});
      graph.forEachNode(function(id){graph.setNodeAttribute(id,"size",id===focus?12:(a.size||3));});
      var ekey=null;
      graph.forEachEdge(function(k,at,src,tgt){if(src===rec.from&&tgt===rec.to&&at.callee===rec.callee)ekey=k;});
      if(ekey){graph.setEdgeAttribute(ekey,"color","#ffb547");graph.setEdgeAttribute(ekey,"size",4);}
      renderer.refresh();
    }
    selected=focus; activateTab("evidence");
    fetch("/api/unit?id="+encodeURIComponent(focus)).then(function(r){return r.json();})
      .then(function(d){renderDossier(d);}).catch(function(){});
  }
  document.addEventListener("click",function(e){
    var rrow=e.target.closest?e.target.closest("[data-refusal-tier]"):null;
    if(rrow){
      var tier=rrow.dataset.refusalTier; var samples=[];
      (data.edges||[]).concat(data.absent||[]).forEach(function(e){
        if((e.resolution||"")!=="refused") return;
        var k=e.refusal_code || (e.lookups||[]).map(function(l){return l.tier;}).filter(Boolean).join(",")||"refused";
        if(k===tier) samples.push(e);
      });
      document.getElementById("callinfo").innerHTML='<div class="row ghost"><b>'+esc(tier)+'</b><div class="k">'+samples.length+' cases</div></div>'+
        samples.slice(0,8).map(function(e){ return '<div class="row ghost" data-from="'+esc(e.from||"")+'" data-to="'+esc(e.to||"")+'" data-callee="'+esc(e.callee||"")+'" data-absent="1"><span class="badge ghost">'+esc(e.decision||"refused")+'</span>'+esc(e.callee||"?")+'<div class="k">'+esc((e.from||"").slice(0,10))+' / '+esc(e.missing_fact||e.fact_link||"")+' — '+esc(e.explain||"")+'</div></div>'; }).join('');
      return;
    }
    var row=e.target.closest?e.target.closest("[data-from]"):null;
    if(row) openCall({from:row.dataset.from,to:row.dataset.to,callee:row.dataset.callee,absent:row.dataset.absent});
  });
  function inspect(){
    if(!selected||!data){
      document.getElementById("evidence").innerHTML='<div class="muted">select a node to inspect decisions</div>';
      document.getElementById("absent").innerHTML='<div class="muted">no call site selected</div>';return;}
    var rows=(data.edges||[]).filter(function(e){return e.from===selected||e.to===selected;}).slice(0,16);
    var arows=(data.absent||[]).filter(function(e){return e.from===selected;}).slice(0,16);
    document.getElementById("evidence").innerHTML=rows.length?rows.map(function(e){
      return '<div class="row hit" data-from="'+esc(e.from)+'" data-to="'+esc(e.to||"")+'" data-callee="'+esc(e.callee)+'"><span class="badge '+e.resolution+'">'+esc(e.resolution)+'</span>'+esc(e.callee)+
        '<div class="k">→ '+esc(e.to===selected?'this':e.to.slice(0,10))+' / '+esc(e.fact_link)+'</div>'+lk(e)+'</div>';
    }).join(''):'<div class="muted">no evidenced calls</div>';
    document.getElementById("absent").innerHTML=arows.length?arows.map(function(e){
      return '<div class="row ghost" data-from="'+esc(e.from)+'" data-callee="'+esc(e.callee)+'" data-absent="1"><span class="badge ghost">'+esc(e.decision)+'</span>'+esc(e.callee)+
        '<div class="k">'+esc(e.resolution)+' / '+esc(e.fact_link)+'</div>'+lk(e)+'</div>';
    }).join(''):'<div class="muted">no absent decisions</div>';
  }
  function timeline(ev){
    var el=document.getElementById("timeline"),d=ev.delta||{},row=document.createElement("div");
    row.className="row";
    row.innerHTML='<span class="badge exact">REV '+ev.revision+'</span>'+esc(ev.graph_hash.slice(0,10))+
      '<div class="k">'+esc(ev.calls_edges)+' calls / '+esc(ev.units)+' units</div>'+
      '<div class="k">+'+(d.added_units||0)+'u -'+(d.removed_units||0)+'u · +'+(d.added_edges||0)+'e -'+(d.removed_edges||0)+'e</div>';
    el.insertBefore(row,el.firstChild);while(el.children.length>14)el.removeChild(el.lastChild);
  }
  function reload(){fetch("/api/snapshot").then(function(r){return r.json();}).then(function(p){build(p);inspect();}).catch(function(){});}
  fetch("/api/health").then(function(r){return r.json();}).then(function(h){
    if(h&&h.folder){document.getElementById("casebar").innerHTML="PROJECT <b>"+esc(h.case||"case")+
      "</b> · ROOT "+esc(h.folder)+" · FILE "+(h.target||"all files");}
  }).catch(function(){});
  fetch("/api/snapshot").then(function(r){return r.json();}).then(function(p){build(p);setTimeout(autoBlueprint,50);});
  var src=new EventSource("/events");
  src.onmessage=function(e){try{var p=JSON.parse(e.data);
    if(p.type==="hello"){document.getElementById("hud-status").innerHTML="STREAM <b>LIVE</b>";}
    else if(p.type==="scan"){timeline(p);reload();}}catch(err){}};
  src.onopen=function(){document.getElementById("hud-status").innerHTML="STREAM <b>LIVE</b>";document.getElementById("chip-gate").className="chip";};
  src.onerror=function(){
    document.getElementById("hud-status").innerHTML="STREAM <b>RECONNECTING</b>";
    document.getElementById("chip-gate").className="chip bad";
    var tries=0, iv=setInterval(function(){
      tries++;
      fetch("/api/health").then(function(r){return r.json();}).then(function(h){
        if(h.ok){clearInterval(iv); rebuildGraph();
          document.getElementById("hud-status").innerHTML="STREAM <b>RECOVERED</b>";
          document.getElementById("chip-gate").className="chip";}
      }).catch(function(){});
      if(tries>60) clearInterval(iv);
    },1000);
  };
  function rebuildGraph(){
    fetch("/api/snapshot").then(function(r){return r.json();}).then(function(p){
      data=p; if(renderer){renderer.refresh();} build(p); inspect();
    }).catch(function(){});
  }

  document.getElementById("q").addEventListener("input",function(e){
    query=e.target.value.toLowerCase();if(!query){reload();return;}
    graph.forEachNode(function(id,a){var hit=(a.label+" "+(a.file||"")).toLowerCase().indexOf(query)>=0;
      graph.setNodeAttribute(id,"size",hit?12:2);graph.setNodeAttribute(id,"color",hit?"#ffb547":"#1a2740");});
    renderer.refresh();
  });
  document.addEventListener("keydown",function(e){
    if(e.key==="k"&&(e.ctrlKey||e.metaKey)){e.preventDefault();document.getElementById("q").focus();}
    if(e.key==="Escape"){document.getElementById("q").value="";query="";reload();}
  });
  function activateTab(name){
    document.querySelectorAll('#tabs .btn').forEach(function(b){b.classList.toggle('on',b.dataset.tab===name);});
    document.querySelectorAll('[data-panel]').forEach(function(el){el.classList.toggle('active',el.dataset.panel===name);});
  }
  document.querySelectorAll('#tabs .btn').forEach(function(b){b.addEventListener('click',function(){activateTab(b.dataset.tab);});});
  activateTab('evidence');
  document.querySelectorAll("[data-basis]").forEach(function(cb){cb.addEventListener("change",function(){
    basis[cb.dataset.basis]=cb.checked;reload();});});
  document.getElementById("fit").addEventListener("click",function(){
    if(bpOn){bpScale=0.85;bpOx=0;bpOy=0;bpDraw();return;} fitBounds();});
  document.getElementById("focus").addEventListener("click",function(){
    if(bpOn){document.getElementById("hud-status").innerHTML="FOCUS <b>SWITCH TO GRAPH</b>";return;}
    if(!selected){document.getElementById("hud-status").innerHTML="FOCUS <b>SELECT NODE</b>";return;}
    focusMode=selected;applyFocus(selected);});
  document.getElementById("clearfocus").addEventListener("click",function(){
    focusMode=null;if(bpOn||!renderer)return;applyLayout(layoutMode);renderer.refresh();});
  document.getElementById("layout").addEventListener("click",function(){
    if(bpOn){document.getElementById("hud-status").innerHTML="LAYOUT <b>SWITCH TO GRAPH</b>";return;}
    layoutMode=layoutMode==="tree"?"cluster":"tree";
    if(layoutMode==="cluster")clusterLayout(); else applyLayout(layoutMode);
    document.getElementById("hud-status").innerHTML="LAYOUT <b>"+layoutMode.toUpperCase()+"</b>";
  });
  document.getElementById("callers").addEventListener("click",function(){pivot("to");});
  document.getElementById("callees").addEventListener("click",function(){pivot("from");});
  function pivot(side){if(!selected||!data)return;var rows=(data.edges||[]).filter(function(e){return e[side]===selected;});
    var ids=rows.map(function(e){return side==="to"?e.from:e.to;});
    graph.forEachNode(function(id){graph.setNodeAttribute(id,"size",ids.indexOf(id)>=0?10:2);});renderer.refresh();}
  document.getElementById("setA").addEventListener("click",function(){ptA=selected;});
  document.getElementById("setB").addEventListener("click",function(){ptB=selected;});
  document.getElementById("trace").addEventListener("click",function(){
    if(!ptA||!ptB||!graph.hasNode(ptA)||!graph.hasNode(ptB))return;
    var prev={},dist={};dist[ptA]=0;var q=[ptA];
    while(q.length){var cur=q.shift();if(cur===ptB)break;
      graph.neighbors(cur).forEach(function(nb){if(dist[nb]===undefined){dist[nb]=dist[cur]+1;prev[nb]=cur;q.push(nb);}});}
    if(dist[ptB]===undefined)return;
    var path=[],cur=ptB;while(cur){path.push(cur);cur=prev[cur];}
    var set={};path.forEach(function(id){set[id]=1;});
    graph.forEachNode(function(id){graph.setNodeAttribute(id,"color",set[id]?"#ffb547":"#1a2740");
      graph.setNodeAttribute(id,"size",set[id]?10:2);});renderer.refresh();
    document.getElementById("hud-status").innerHTML="TRACE <b>"+path.length+" HOPS</b>";
  });
  document.getElementById("bookmark").addEventListener("click",function(){
    if(!selected)return;caseNotes.notes.push({id:selected,text:document.getElementById("note").value.trim()||"(no note)"});
    document.getElementById("note").value="";saveNotes();loadNotes();});
  var app=document.getElementById('app'),leftOpen=true,rightOpen=true;
  if(window.innerWidth<=1200){
    rightOpen=false;app.classList.add('right-closed');
    document.getElementById('toggle-right').classList.add('on');
  }
  document.getElementById('toggle-left').addEventListener('click',function(){
    leftOpen=!leftOpen; app.classList.toggle('left-closed',!leftOpen);
    document.getElementById('toggle-left').classList.toggle('on',!leftOpen);
    setTimeout(function(){if(bpOn){bpDraw();return;} if(renderer){renderer.refresh();fitBounds();}},60);
  });
  document.getElementById('toggle-right').addEventListener('click',function(){
    rightOpen=!rightOpen; app.classList.toggle('right-closed',!rightOpen);
    document.getElementById('toggle-right').classList.toggle('on',!rightOpen);
    setTimeout(function(){if(bpOn){bpDraw();return;} if(renderer){renderer.refresh();fitBounds();}},60);
  });
  document.querySelectorAll('.sec>h2').forEach(function(h){
    h.addEventListener('click',function(){h.parentElement.classList.toggle('collapsed');});
  });
  var browsePath="", selectedPath=null, selectedIsDir=null;
  function browse(path){
    fetch("/api/browse?path="+encodeURIComponent(path||"")).then(function(r){return r.json();}).then(function(d){
      browsePath=d.path;
      document.getElementById("browsepath").textContent=d.path;
      var box=document.getElementById("browse");
      box.innerHTML='<div class="row" data-up="1">.. UP</div>'+(d.entries||[]).map(function(e){
        return '<div class="row" data-p="'+esc(e.path)+'" data-d="'+(e.dir?1:0)+'">'+
          (e.dir?'[DIR] ':'[RS] ')+esc(e.name)+'</div>';}).join('');
      box.querySelector('[data-up]').addEventListener('click',function(){
        browse(browsePath.substring(0,browsePath.lastIndexOf('\\'))||'');});
      box.querySelectorAll("[data-p]").forEach(function(row){
        row.addEventListener("click",function(){
          selectedPath=row.dataset.p; selectedIsDir=row.dataset.d==="1";
          document.getElementById("selected").textContent=selectedPath;
          if(selectedIsDir) browse(selectedPath);
        });
      });
    });
  }
  function sendOpen(mode){
    if(!selectedPath){document.getElementById("hud-status").innerHTML="SELECT <b>A PATH</b>";return;}
    if(mode==="rs"&&selectedIsDir){document.getElementById("hud-status").innerHTML="PICK <b>A .RS FILE</b>";return;}
    if(mode==="folder"&&!selectedIsDir){document.getElementById("hud-status").innerHTML="PICK <b>A FOLDER</b>";return;}
    function openWith(root,rel){
      var name=document.getElementById("projname").value.trim()||(root.substring(root.lastIndexOf('\\')+1)||"case");
      fetch("/api/open",{method:"POST",headers:{"Content-Type":"application/json"},
        body:JSON.stringify({path:root,name:name,target:rel})})
        .then(function(r){return r.json();}).then(function(d){
          document.getElementById("hud-status").innerHTML=d.ok?"PROJECT <b>OPENED</b>":"OPEN <b>FAILED</b>";
          if(d.ok)setTimeout(function(){location.reload();},900);
        });
    }
    if(selectedIsDir){ openWith(selectedPath,null); return; }
    fetch("/api/rootfor?path="+encodeURIComponent(selectedPath)).then(function(r){return r.json();}).then(function(d){
      var root=d.root;
      var rel=selectedPath.substring(root.length+1);
      openWith(root,rel);
    });
  }
  document.getElementById("openfolder").addEventListener("click",function(){sendOpen("folder");});
  document.getElementById("opensource").addEventListener("click",function(){sendOpen("rs");});
  document.getElementById("refreshbrowse").addEventListener("click",function(){browse(browsePath);});
  document.getElementById("up").addEventListener("click",function(){browse(browsePath.substring(0,browsePath.lastIndexOf('\\'))||'');});
  document.getElementById("usecurrent").addEventListener("click",function(){
    fetch("/api/case").then(function(r){return r.json();}).then(function(c){
      browse(c.root||""); document.getElementById("projname").value=c.name||"";
    });});
  fetch("/api/case").then(function(r){return r.json();}).then(function(c){browse(c.root||"");})
    .catch(function(){browse("");});
  window.__loreDebug={openCall:openCall,inspect:inspect,graph:graph,getRenderer:function(){return renderer;}};

  /* ── BLUEPRINT VIEW ─────────────────────────────────────────────
     A deterministic architecture-diagram renderer: boxes grouped by
     file, degree-ranked hubs, curved basis-coloured links with arrows. */
  var bpOn=false, bpCanvas=document.getElementById("bp"), bpCtx=bpCanvas.getContext("2d");
  var bpScale=0.85, bpOx=0, bpOy=0, bpNodes=[], bpEdges=[], bpHit=[];
  var bpColor={exact:"#4ade80",inferred:"#60a5fa",heuristic:"#fbbf24",package:"#e879f9"};

  function bpLayout(p){
    var byFile={};
    (p.nodes||[]).forEach(function(n){
      var f=n.file||"(root)"; (byFile[f]=byFile[f]||[]).push(n);
    });
    var files=Object.keys(byFile).sort();
    // Pick hubs by degree so a 955-unit repo stays readable.
    var all=[].concat.apply([],files.map(function(f){return byFile[f];}));
    all.sort(function(a,b){return (b.degree||0)-(a.degree||0);});
    var cap=+(document.getElementById("bphubs")||{}).value||0;
    var keep={};
    (cap>0?all.slice(0,cap):all).forEach(function(n){keep[n.id]=1;});
    var y=40, bpn=[];
    files.forEach(function(f){
      var kids=(byFile[f]||[]).filter(function(n){return keep[n.id];});
      if(!kids.length)return;
      bpn.push({id:"file:"+f,label:f.split("\\").pop(),kind:"file",x:40,y:y,w:180,h:26,file:f});
      y+=38;
      kids.forEach(function(n){
        bpn.push({id:n.id,label:n.label+(n.ghost?" !":""),kind:n.kind,x:270,y:y,w:200,h:24,
          file:f,degree:n.degree||0,ghost:n.ghost||0,hot:n.hotness||0});
        y+=30;
      });
      y+=16;
    });
    bpNodes=bpn;
    var ids={}; bpn.forEach(function(n){ids[n.id]=n;});
    bpEdges=[];
    (p.edges||[]).forEach(function(e){
      var a=ids[e.from],b=ids[e.to];
      if(!a||!b)return;
      bpEdges.push({a:a,b:b,basis:e.basis,callee:e.callee});
    });
    bpDraw();
    document.getElementById("hud-status").innerHTML="BLUEPRINT <b>"+bpn.length+" nodes</b>";
  }
  function bpDraw(){
    var dpr=window.devicePixelRatio||1, w=bpCanvas.clientWidth, h=bpCanvas.clientHeight;
    bpCanvas.width=Math.floor(w*dpr); bpCanvas.height=Math.floor(h*dpr);
    bpCtx.setTransform(dpr,0,0,dpr,0,0);
    bpCtx.fillStyle="#080d17";bpCtx.fillRect(0,0,w,h);
    bpCtx.save(); bpCtx.translate(bpOx,bpOy); bpCtx.scale(bpScale,bpScale);
    // links
    bpEdges.forEach(function(e){
      var a=e.a,b=e.b;
      var x1=a.x+a.w,y1=a.y+a.h/2,x2=b.x,y2=b.y+b.h/2;
      bpCtx.strokeStyle=bpColor[e.basis]||"#334155";
      bpCtx.globalAlpha=0.62; bpCtx.lineWidth=1.2;
      bpCtx.beginPath();bpCtx.moveTo(x1,y1);
      var mx=(x1+x2)/2;bpCtx.bezierCurveTo(mx,y1,mx,y2,x2,y2);bpCtx.stroke();
      bpCtx.beginPath();bpCtx.moveTo(x2,y2);bpCtx.lineTo(x2-7,y2-3);bpCtx.lineTo(x2-7,y2+3);bpCtx.closePath();
      bpCtx.fillStyle=bpCtx.strokeStyle;bpCtx.fill();bpCtx.globalAlpha=1;
    });
    // boxes
    bpHit=[];
    bpNodes.forEach(function(n){
      var y=n.y, h=n.h, x=n.x;
      bpCtx.fillStyle=n.kind==="file"?"#10243a":"#111c30";
      bpCtx.strokeStyle=n.ghost?"#fb7185":n.hot?"#fbbf24":
        (n.kind==="file"?"#2dd4bf":"#263658");
      bpCtx.lineWidth=n.kind==="file"?1.6:1;
      bpCtx.beginPath();
      var r=4;bpCtx.moveTo(x+r,y);bpCtx.lineTo(x+n.w-r,y);bpCtx.quadraticCurveTo(x+n.w,y,x+n.w,y+r);
      bpCtx.lineTo(x+n.w,y+h-r);bpCtx.quadraticCurveTo(x+n.w,y+h,x+n.w-r,y+h);
      bpCtx.lineTo(x+r,y+h);bpCtx.quadraticCurveTo(x,y+h,x,y+h-r);
      bpCtx.lineTo(x,y+r);bpCtx.quadraticCurveTo(x,y,x+r,y);bpCtx.closePath();
      bpCtx.fill();bpCtx.stroke();
      bpCtx.fillStyle=n.kind==="file"?"#7fdbd0":"#dce6ff";
      bpCtx.font=n.kind==="file"?"bold 11px ui-monospace, monospace":"10px ui-monospace, monospace";
      bpCtx.fillText(n.label.slice(0,28)||"unit",x+8,y+h/2+3);
      if(n.degree){bpCtx.fillStyle="#8ab4ff";bpCtx.font="9px ui-monospace, monospace";
        bpCtx.fillText(String(n.degree),x+n.w-18,y+h/2+3);}
      bpHit.push({n:n,x:x,y:y,w:n.w,h:h});
    });
    bpCtx.restore();
  }
  function bpPick(mx,my){
    var x=(mx-bpOx)/bpScale,y=(my-bpOy)/bpScale;
    for(var i=bpHit.length-1;i>=0;i--){var r=bpHit[i];
      if(x>=r.x&&x<=r.x+r.w&&y>=r.y&&y<=r.y+r.h)return r.n;}
    return null;
  }
  bpCanvas.addEventListener("wheel",function(e){
    e.preventDefault();var r=bpCanvas.getBoundingClientRect(),mx=e.clientX-r.left,my=e.clientY-r.top;
    var wx=(mx-bpOx)/bpScale,wy=(my-bpOy)/bpScale;
    bpScale=Math.min(3,Math.max(0.08,bpScale*(e.deltaY>0?0.9:1.11)));
    bpOx=mx-wx*bpScale;bpOy=my-wy*bpScale;bpDraw();
  },{passive:false});
  var bpDrag=false,bpLast=null,bpDragNode=null;
  bpCanvas.addEventListener("mousedown",function(e){
    var r=bpCanvas.getBoundingClientRect();
    bpDragNode=bpPick(e.clientX-r.left,e.clientY-r.top);
    bpDrag=true;bpLast=[e.clientX,e.clientY];
  });
  window.addEventListener("mouseup",function(){bpDrag=false;bpDragNode=null;});
  bpCanvas.addEventListener("mousemove",function(e){
    if(!bpDrag||!bpLast)return;
    if(bpDragNode){
      bpDragNode.x+=(e.clientX-bpLast[0])/bpScale;
      bpDragNode.y+=(e.clientY-bpLast[1])/bpScale;
    }else{
      bpOx+=e.clientX-bpLast[0];bpOy+=e.clientY-bpLast[1];
    }
    bpLast=[e.clientX,e.clientY];bpDraw();
  });
  bpCanvas.addEventListener("click",function(e){
    var r=bpCanvas.getBoundingClientRect(),n=bpPick(e.clientX-r.left,e.clientY-r.top);
    if(!n)return;
    activateTab("evidence");
    if(n.id.startsWith("file:")){
      var f=n.file,rows=(data.nodes||[]).filter(function(x){return x.file===f;});
      document.getElementById("evidence").innerHTML='<div class="row hit"><b>'+esc(n.label)+'</b>'+
        '<div class="k">'+esc(f)+' · '+rows.length+' units</div></div>'+
        rows.slice(0,12).map(function(x){
          return '<div class="row" data-node="'+esc(x.id)+'">'+esc(x.label)+' <span class="k">'+esc(x.kind||"")+'</span></div>';
        }).join('');
      document.getElementById("dossier").innerHTML='<div class="row hit"><b>'+esc(f)+'</b>'+
        '<div class="k">file container · click a unit below</div></div>';
      return;
    }
    selected=n.id;inspect();
    fetch("/api/unit?id="+encodeURIComponent(n.id)).then(function(q){return q.json();})
      .then(function(d){renderDossier(d);}).catch(function(){});
    var ev=(data.edges||[]).find(function(x){return x.from===n.id||x.to===n.id;});
    if(ev)openCall({from:ev.from,to:ev.to,callee:ev.callee});
  });
  bpCanvas.addEventListener("mousemove",function(e){
    if(bpDrag)return;
    var r=bpCanvas.getBoundingClientRect(),n=bpPick(e.clientX-r.left,e.clientY-r.top);
    var tip=document.getElementById("tip");
    if(!tip)return;
    if(n){
      tip.innerHTML='<b>'+esc(n.label)+'</b><span class="k">'+esc(n.kind||"")+' · '+esc(n.file||"")+'</span>'+
        '<span class="k">click=dossier · drag=move</span>';
      tip.style.left=(e.clientX-r.left+14)+"px";tip.style.top=(e.clientY-r.top+14)+"px";
      tip.style.display="block";
    }else tip.style.display="none";
  });
  document.getElementById("bphubs").addEventListener("change",function(){if(bpOn)bpLayout(data||{});});
  function autoBlueprint(){
    if(bpOn||window.__loreAutoBp||!data||!data.nodes||!data.nodes.length)return;
    window.__loreAutoBp=true;
    bpOn=true;
    bpCanvas.style.display="block";
    var ring=document.getElementById("ring");if(ring)ring.style.display="none";
    document.getElementById("sigma").style.display="none";
    document.getElementById("blueprint").classList.add("on");
    bpScale=0.85;bpOx=0;bpOy=0;bpLayout(data);
  }
  document.getElementById("blueprint").addEventListener("click",function(){
    bpOn=!bpOn;
    bpCanvas.style.display=bpOn?"block":"none";
    document.getElementById("sigma").style.display=bpOn?"none":"block";
    document.getElementById("blueprint").classList.toggle("on",bpOn);
    if(bpOn){bpScale=0.85;bpOx=0;bpOy=0;bpLayout(data||{});}
    else if(renderer){renderer.refresh();resize();fitBounds();}
  });
  window.addEventListener("resize",function(){if(bpOn)bpDraw();});
})();
