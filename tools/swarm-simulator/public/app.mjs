import {analyzeSoak,formatSoak,maxSoakBytes} from './soak.mjs';
import {baseline,presets,applyPreset,presetName,normalize,limits,bounds,resources,capacity,maxFit,stressPlan} from './model.mjs';
import {icon} from './icons.mjs';
import {setupGraph} from './graph.mjs';
import {colors,fmt,pct,short,chartSetup} from './plot.mjs';
import {explain,report,rolesText} from './stats.mjs';
const $=id=>document.getElementById(id);
document.querySelectorAll('i[data-i]').forEach(i=>i.outerHTML=icon(i.dataset.i));
const setGraph=setupGraph(),setChart=chartSetup();
let configs=[{...baseline},{...presets.ten}],active=0,comparing=false,scope='all',snapshot=null;
const current=()=>configs[active];
const picked=()=>configs.slice(0,comparing?2:1);
const local=document.documentElement.hasAttribute('data-local');
function roleFor(c){
  const role=$('role').value;
  if(scope==='all')return 'all';
  if(!c.relays&&role==='seedRelay')return 'seed';
  if(!c.relays&&role==='relay')return 'peer';
  return role;
}
const checks=n=>n?'true':'false';
const decimal=k=>['ram','cores','cpuLoad','cpuPeer','cpuMbps'].includes(k);
function field(key,label,unit='',slider=false){
  return '<div class="line"><div class="row"><label for="f-'+key+'">'+label+'</label><div class="field"><input type="number" inputmode="'+(decimal(key)?'decimal':'numeric')+'" id="f-'+key+'" data-number="'+key+'" step="'+(decimal(key)?'any':'1')+'" aria-label="'+label+(unit?' ('+unit+')':'')+'">'+(unit?'<span>'+unit+'</span>':'')+'</div></div>'+
  (slider?'<input type="range" aria-label="'+label+' slider" data-slider="'+key+'">':'')+'</div>';
}
function drawer(title,ic,body,open=false,id=''){
  return '<details '+(open?'open':'')+' id="'+id+'"><summary>'+icon(ic)+title+icon('down',16)+'</summary><div class="drawer">'+body+'</div></details>';
}
$('controls').innerHTML=field('nodes','Modeled live nodes','',true)+field('fanout','Connection fanout','',true)+
  '<div class="line row"><span>Transport</span><div class="switch" role="group" aria-label="Transport"><button data-transport="tcp">TCP</button><button data-transport="quic">QUIC</button></div></div>'+
  field('clients','Transfer clients','',true)+field('file','File size','MiB');
$('groups').innerHTML=drawer('Relay capacity','relay',field('relays','Relay nodes')+field('slots','Slots per relay')+field('share','Relay share','%',true),true,'relayGroup')+
 drawer('Resource budgets','gauge',field('ram','Host memory','GiB')+field('usedMiB','Other RAM in use','MiB')+field('cores','CPU cores')+field('cpuLoad','Other CPU load','%')+field('bandwidth','Bandwidth','Mbps')+field('sockets','Listener sockets')+field('fds','Open files')+field('reserve','Reserve','%',true)+'<p class="subtle">Host budgets apply to the whole swarm. Reserve applies to both views.</p><div id="hostImport"></div>',true,'budgets')+
 drawer('Runner & schedule','clock',
 '<div class="line row"><label for="runner">Runner</label><div class="selectbox"><select id="runner"><option value="swarm">swarm-stress</option><option value="core">stress-core</option></select>'+icon('down',16)+'</div></div>'+
 field('users','Virtual users')+'<p class="subtle">Use 0 for the built-in tiers only or 2–1,000,000 for a directory milestone. Live gauges exclude this earlier stage.</p>'+
 field('cycles','Transfer cycle cap')+field('interval','Activity interval','s')+field('hours','Duration','h')+field('sample','Sample every','s')+field('restart','Restart every','s')+'<p class="subtle">Set restarts to 0 to disable them.</p>',false,'schedule');
$('nodefields').innerHTML=field('nodeRam','Memory','MiB')+field('nodeBw','Bandwidth','Mbps')+field('nodeFds','Open files')+field('nodeLinks','Link cap');
for(const id of ['machine','hostImport']){
 $(id).innerHTML=local?'<button class="button import">Use machine resources</button><p class="subtle">Import available memory and the open-file limit when available. Bandwidth stays manual.</p>':
 '<span class="subtle">Use your available budgets. The localhost version can read machine limits.</span>';
}
if(matchMedia('(max-width:935px)').matches){
 $('relayGroup').open=false;
 $('budgets').open=false;
}
const buttons=(selector,key,value)=>document.querySelectorAll(selector).forEach(el=>{
 const selected=el.dataset[key]===String(value);
 el.classList.toggle('active',selected);el.setAttribute('aria-pressed',checks(selected));
});
const isLog=key=>['nodes','clients','fanout'].includes(key);
const fromPos=(p,a,b)=>Math.max(a,Math.min(b,Math.round(a*(b/a)**(p/1000))));
function fields(keep){
 const c=current();
 document.querySelectorAll('[data-number]').forEach(el=>{
   const k=el.dataset.number,[min,max]=bounds(c,k);
   el.min=min;el.max=max;el.title=fmt(min)+' – '+fmt(max);
   if(el!==keep)el.value=c[k];
 });
 document.querySelectorAll('[data-slider]').forEach(el=>{
   const k=el.dataset.slider,[a,b]=bounds(c,k);
   el.min=isLog(k)?0:a;el.max=isLog(k)?1000:b;
   el.disabled=b===a;
   el.value=isLog(k)?(b===a?0:1000*Math.log(c[k]/a)/Math.log(b/a)):c[k];
   el.style.setProperty('--p',(el.value-el.min)*100/(el.max-el.min)+'%');
   el.setAttribute('aria-valuetext',fmt(c[k]));
 });
 buttons('[data-transport]','transport',c.transport);
 buttons('[data-tab]','tab',active);
 buttons('[data-scope]','scope',scope);
 $('runner').value=c.runner;
 $('preset').value=presetName(c);
}
function update(config,keep=null){
 const next=normalize(config);
 configs[active]=next;
 const changed=Object.keys(limits).filter(k=>next[k]!==config[k]);
 $('adjusted').textContent=changed.length?'Adjusted '+changed.map(k=>$('f-'+k)?.closest('.line').querySelector('label').textContent||k).join(', ')+' to fit input limits.':'';
 render(keep);
}
document.addEventListener('input',e=>{
 const el=e.target,k=el.dataset.number||el.dataset.slider;
 if(!k)return;
 const [min,max]=bounds(current(),k);
 const v=el.dataset.slider&&isLog(k)?fromPos(+el.value,min,max):el.valueAsNumber;
 if(!Number.isFinite(v)||v<min||v>max||(!decimal(k)&&!Number.isInteger(v)))return;
 // Do not truncate fanout, clients and relay settings on an intermediate digit.
 if(el.dataset.number==='nodes'&&v<=Math.max(current().fanout,current().clients,current().relays))return;
 update({...current(),[k]:v},el);
});
document.addEventListener('focusout',e=>{
 const k=e.target.dataset.number;
 if(!k)return;
 const v=e.target.valueAsNumber;
 if(!Number.isFinite(v)){e.target.value=current()[k];return}
 if(v!==current()[k])update({...current(),[k]:v});
 e.target.value=current()[k];
});
document.addEventListener('keydown',e=>{
 if(e.key==='Enter'&&e.target.dataset.number)e.target.blur();
});
$('runner').onchange=()=>update({...current(),runner:$('runner').value});
$('preset').onchange=()=>update(applyPreset(current(),$('preset').value));
$('reset').onclick=()=>{update({...baseline});$('fit').click()};
$('compare').onclick=()=>{
 comparing=!comparing;active=comparing?1:0;
 $('tabs').hidden=$('comparison').hidden=!comparing;
 $('compare').setAttribute('aria-pressed',checks(comparing));$('compare').classList.toggle('on',comparing);
 $('compare').innerHTML=icon(comparing?'close':'compare')+(comparing?'Exit comparison':'Compare');
 update(current());
};
$('role').onchange=()=>render();
function show(title,body){
 $('modal').classList.toggle('done',title==='DONE');
 $('dialogtitle').textContent=title;$('dialogbody').innerHTML=body;
 if(!$('modal').open)$('modal').showModal();
 $('modal').scrollTop=0;
}
$('close').onclick=()=>$('modal').close();
$('modal').addEventListener('click',e=>{
 if(e.target===$('modal')&&(e.clientX<e.target.getBoundingClientRect().left||e.clientX>e.target.getBoundingClientRect().right||e.clientY<e.target.getBoundingClientRect().top||e.clientY>e.target.getBoundingClientRect().bottom))e.target.close();
});
$('modal').onclose=()=>{$('dialogbody').innerHTML=''};
function assumptions(){
 const body='<p>These are planning estimates. No live test runs here. Adjust the costs below for '+(active?'config B':'config A')+' using measurements from your own workload.</p><div class="modelinputs">'+field('cpuPeer','CPU per node','mCPU')+field('cpuLink','CPU per endpoint','µCPU')+field('cpuMbps','CPU per Mbps','mCPU')+field('baseMiB','Base per node','MiB')+field('endpointKiB','Per endpoint','KiB')+field('known','Visible peers','%')+field('recordKiB','Per known peer','KiB')+field('bufferMiB','Transfer buffer','MiB')+field('window','Transfer window','s')+field('overhead','Overhead','%')+field('idleKiB','Idle per link','KiB/s')+field('openFiles','Other open files')+field('reserve','Reserve','%').replace('f-reserve','modal-reserve').replace('f-reserve','modal-reserve')+'</div><button class="button primary" data-done>Done</button>'+
 explain.map(([heading,desc])=>'<h3>'+heading+'</h3><p>'+desc+'</p>').join('')+
 '<h3>Runner references</h3><p>TheMatrix’s overnight command sets the initial workload. The overnight baseline uses two relays. Both script presets use 16 relays. The default reservation budget is 128 per relay. Check your checkout for changes. All other cost and budget defaults are illustrative.</p><p>'+['stress','config','dht'].map(n=>'<a href="https://github.com/jordanlegare/TheMatrix/blob/main/src/'+n+'.rs" target="_blank" rel="noopener noreferrer">src/'+n+'.rs</a>').join(' · ')+'</p>';
 show('Model assumptions',body);fields();
}
$('model').onclick=$('footmodel').onclick=$('estimates').onclick=assumptions;
$('inspect').onclick=()=>{
 show('Inspect a measured soak',
   '<p>Select one TCP or QUIC <code>live-soak.csv</code>. The browser reads it locally. This report stays separate from the model.</p>'+
   '<section><input id="csv" aria-label="Select live-soak.csv" type="file" accept=".csv,text/csv"></section>'+
   '<pre role="status" id="soakresult" hidden></pre>'+
   '<p class="subtle">The sustained RSS growth check is enabled only when <code>THEMATRIX_STRESS_MAX_RSS_GROWTH_MIB</code> is set. A passing test can still have rising memory usage.</p>');
 const input=$('csv'),result=$('soakresult');
 input.onchange=async()=>{
   const file=input.files[0];
   if(!file)return;
   result.hidden=false;
   try{
     if(file.size>maxSoakBytes)throw Error('Choose a live-soak.csv up to 16 MiB.');
     const contents=await file.text();
     if(input.files[0]===file)result.textContent=formatSoak(analyzeSoak(contents));
   }catch(error){result.textContent=error.message}
 };
};
function commands(){
 show('Stress commands','<p>Each command runs one transport from the repository root. The two scripts run TCP and QUIC sequentially. The model’s budgets, relay share, per-relay slots and cost assumptions stay in the simulator.</p>'+
 picked().map((c,i)=>{
 const plan=stressPlan(c);
 return '<section><div class="row"><h3>Config '+(i?'B':'A')+' · '+fmt(plan.env.LIVE_NODES)+' live workers</h3><button class="button" data-copy="'+i+'">'+icon('copy',16)+'Copy</button></div>'+
 '<p class="subtle">Virtual tiers · '+plan.directory.map(n=>fmt(n)).join(' / ')+'</p>'+
 (plan.changes.length?'<div class="callout">Runner adjustments · '+plan.changes.join(' · ')+'.</div>':'')+
 '<pre id="cmd'+i+'">'+plan.command+'</pre></section>';
 }).join('')+'<p>The runner accepts 2–256 live nodes, fanout up to 8, and no more transfer clients than fanout. USERS adds a virtual directory and topology milestone, up to 1,000,000 peers. The built-in 10,000 tier runs even when USERS is omitted. Live and virtual stages have different resource needs.</p><p>Run configurations separately. Use distinct output directories to preserve both runs. Input bounds do not guarantee a successful test.</p>');
}
$('commands').onclick=commands;
function exportStats(){
 if(!comparing&&finished&&roleFor(current())===finished.run.role&&Object.keys(baseline).every(k=>current()[k]===finished.run.config[k])){
   download(finished.text);return;
 }
 const text=report(picked(),scope==='all'?'all':$('role').value,snapshot);download(text);
}
function download(text){
 const a=document.createElement('a');
 a.href=URL.createObjectURL(new Blob([text],{type:'text/plain;charset=utf-8'}));
 a.download='simulator.stats';document.body.appendChild(a);a.click();a.remove();setTimeout(()=>URL.revokeObjectURL(a.href),5000);
}
$('stats').onclick=exportStats;
const count=t=>t.limit===null?'None':(t.limit===1e6?'≥ ':'')+fmt(t.limit);
const reason=t=>t.first?t.causes.join(' and ')+' at '+fmt(t.first)+' peers':'No breach through 1,000,000 peers';
function compare(){
 if(!comparing)return;
 const rows=configs.map(c=>{const role=roleFor(c);return {c,r:resources(c,role),t:capacity(c,role),role}});
 const lines=[
   ['Modeled live nodes',x=>fmt(x.c.nodes)],['Live workers in command',x=>fmt(stressPlan(x.c).env.LIVE_NODES)],['Virtual tiers up to',x=>fmt(Math.max(...stressPlan(x.c).directory))],['Runner',x=>x.c.runner==='core'?'stress-core':'swarm-stress'],['Transport · fanout',x=>x.c.transport.toUpperCase()+' · '+x.c.fanout],
   ['Clients · file',x=>fmt(x.c.clients)+' × '+x.c.file+' MiB'],['Relays × slots',x=>fmt(x.c.relays)+' × '+fmt(x.c.slots)],
   ['Soak · sample · restart',x=>x.c.hours+' h · '+fmt(x.c.sample)+' s · '+(x.c.restart?fmt(x.c.restart)+' s':'off')],
   ['Planning limit',x=>count(x.t)+' ('+x.c.reserve+'% reserve)'],['Connections',x=>fmt(x.r.m.links)],
   ['Relay saturation',x=>pct(x.r.m.saturation)],['Listener sockets',x=>fmt(x.r.m.sockets)]];
 if(scope==='node')lines.push(['Node role',x=>rolesText[x.role].replace('One node ','')]);
 for(const key of ['fds','band','ram','cpu']){
   lines.push([{cpu:'CPU cores',fds:'Open files',band:'Bandwidth',ram:'Memory'}[key],(x,i)=>{
     const d=x.r.rows.find(q=>q.key===key);
     return '<span class="'+(d.ratio>1?'over':'')+'">'+fmt(d.used)+' / '+fmt(d.max)+' '+d.unit+'</span><span class="tbar '+(i?'b':'a')+'"><b style="width:'+Math.min(100,d.ratio*100)+'%"></b></span>';
   }]);
 }
 $('comparison').innerHTML='<div class="row"><h2>Side-by-side comparison</h2><button class="button" data-clone>Copy A to B</button></div><table><thead><tr><th>Edit configuration</th>'+['A','B'].map((l,i)=>'<td><button class="'+l.toLowerCase()+'" data-tab="'+i+'" aria-pressed="'+checks(i===active)+'">Config '+l+'</button></td>').join('')+'</tr></thead><tbody>'+
 lines.map(([label,fn])=>'<tr><th>'+label+'</th>'+rows.map((r,i)=>'<td>'+fn(r,i)+'</td>').join('')+'</tr>').join('')+'</tbody></table><p class="caption">Showing config '+(active?'B':'A')+' below. Select a column heading to edit it.</p>';
}
function gauge(d,i){
 const fill=Math.min(1,d.ratio),bad=d.ratio>1;
 const color=bad?'var(--danger)':colors[i];
 const value=i===0&&d.key==='relay'?(isFinite(d.ratio)?pct(d.ratio):'—'):short(d.used);
 const unit=d.key==='relay'?fmt(d.used)+' / '+fmt(d.max)+' slots':d.unit;
 const budget=d.key==='relay'?(d.max?bad?'Over capacity':fmt(d.max-d.used)+' slots free':d.used?'No relay capacity':'Disabled'):
 (bad?pct(d.ratio)+' of budget':'of '+fmt(d.max)+' '+d.unit);
 const arc='M 15 85 A 66 66 0 1 1 147 85';
 return '<button class="gauge" data-metric="'+d.key+'" style="--c:'+color+'" aria-label="'+d.name+', '+fmt(d.used)+' of '+fmt(d.max)+' '+d.unit+'. View calculation"><span class="gtitle">'+icon(d.ic,18)+d.name+'</span>'+
 '<span class="dial"><svg viewBox="0 0 162 96" aria-hidden="true" fill="none" stroke-linecap="round" stroke-width="10"><path d="'+arc+'" stroke="#29323e"/>'+(fill?'<path pathLength="100" d="'+arc+'" stroke="'+color+'" stroke-dasharray="'+fill*100+' 100"/>':'')+'</svg>'+
 '<span class="reading '+(value.length>7?'long':'')+'">'+value+'<span class="unit">'+unit+'</span></span></span><span class="budget '+(bad?'over':'')+'">'+budget+'</span></button>';
}
function resourceInfo(key){
 const c=current(),role=roleFor(c),r=resources(c,role),d=r.rows.find(v=>v.key===key);
 const idx={relay:1,links:0,fds:2,sockets:2,band:3,ram:4}[key];
 show(d.name,'<p>'+rolesText[role]+' · '+fmt(c.nodes)+' peers</p><h3>'+fmt(d.used,5)+' / '+fmt(d.max,5)+' '+d.unit+' · '+pct(d.ratio)+'</h3>'+
 '<p>'+fmt(Math.abs(d.max*(1-c.reserve/100)-d.used),5)+' '+d.unit+' '+(d.used>d.max*(1-c.reserve/100)?'over':'below')+' the planning limit with '+c.reserve+'% reserved.</p><h3>'+explain[idx][0]+'</h3><p>'+explain[idx][1]+'</p>'+
 '<p>Degree '+r.m.degree+' · '+fmt(r.m.knownPeers)+' known peers per node · '+fmt(r.transfers)+' active transfer endpoints'+(r.forwarded?' · '+r.forwarded+' forwarded transfers':'')+'</p><section><button data-model class="button">Edit assumptions</button></section>');
}
function limitsInfo(){
 const c=current(),role=roleFor(c),t=capacity(c,role),raw=capacity(c,role,0);
 show('Modeled peer limits','<p>'+rolesText[role]+'. Each row varies the peer count alone, starting at '+fmt(t.min)+' peers. A dash means no count fits that budget.</p><table><thead><tr><th>Constraint</th><td>'+c.reserve+'% reserve</td><td>Full budget</td></tr></thead><tbody>'+
 [['All limits',t,raw],['Machine only',t.machine,raw.machine],...t.constraints.map(x=>[x.name,x,raw.constraints.find(v=>v.key===x.key)])].map(([name,a,b])=>'<tr><th>'+name+'</th><td>'+count(a).replace('None','—')+'</td><td>'+count(b).replace('None','—')+'</td></tr>').join('')+'</tbody></table>'+
 '<h3>First planning limit</h3><p>'+reason(t)+'. '+explain[5][1]+'</p><p>'+explain[6][1]+'</p><section><button data-export class="button primary">'+icon('save')+'Export simulator.stats</button></section>');
}
function render(keep){
 const c=current(),role=roleFor(c),r=resources(c,role),m=r.m,t=capacity(c,role);
 fields(keep);compare();setGraph(c);
 const plan=stressPlan(c),changes=plan.changes;
 $('stages').innerHTML='<strong>'+fmt(Math.max(...plan.directory))+' virtual users</strong> in the largest directory test, then <strong>'+fmt(plan.env.LIVE_NODES)+' live workers</strong> in the soak.';
 $('notice').hidden=!changes.length;
 if(changes.length)$('notice').innerHTML='Model exceeds live runner bounds. '+changes.join(' · ')+'. <button data-commands>View command</button>';
 $('nodebar').hidden=scope==='all';
 for(const op of $('role').options)op.disabled=!c.relays&&['relay','seedRelay'].includes(op.value);
 if(role!=='all')$('role').value=role;
 $('readouts').innerHTML=[['Live model',fmt(c.nodes)],['Connections',fmt(m.links)],['Avg. degree',m.degree]].map(([label,v])=>'<div><span>'+label+'</span><strong>'+v+'</strong></div>').join('');
 $('cards').innerHTML=r.cards.map(gauge).join('');
 const highest=r.rows[0],over=r.rows.filter(d=>d.ratio>1-c.reserve/100);
 const warning=highest.ratio>1?'Over budget':over.length?'Reserve exceeded':'Within budget';
 $('limit').innerHTML='<div><span class="subtle">'+(role==='all'?'Modeled worker limit':'Network size for this node')+'</span><div class="biglimit">'+count(t)+'<span>'+(t.limit===null?' fit':role==='all'?' workers':' peers')+'</span></div></div>'+
 '<div class="limittxt"><strong>'+(t.first?'First breach · ':'')+reason(t)+'</strong><span>Machine only · '+(t.machine.limit===null?'no fit':count(t.machine)+' peers')+' with '+c.reserve+'% reserved</span></div><button class="button" data-limits>View limits</button>';
 const maxF=maxFit(c,role,'fanout'),maxC=maxFit(c,role,'clients');
 const guidance={cpu:'Lower fanout, concurrent transfers or peer count. Check your per-node CPU cost.',relay:'Add relay slots or lower the share of peers using relays.',band:'Reduce simultaneous transfers or raise the target transfer time.',ram:'Reduce working sets or concurrency, or provide more memory.',sockets:'Reduce live nodes on this host or raise the socket budget.',fds:'Reduce TCP fanout or concurrent transfers. Verify the process file limit.',links:'Lower fanout or revise the node connection limit.'};
 $('health').innerHTML='<div class="row"><h2>Resource headroom</h2><span class="healthstatus '+(over.length?'over':'')+'">'+warning+'</span></div>'+
 (over.length?'<p class="caution">'+over.map(d=>d.name+' · '+pct(d.ratio)).join(' &nbsp; ')+'<br>'+guidance[highest.key]+'</p>':'')+
 '<div class="fitstats">'+[['Open files',fmt(r.files.used)+' / '+fmt(r.files.max)],['Max fanout',maxF||'None fit'],['Max clients',maxC?fmt(maxC):'None fit'],['Reserved',c.reserve+'%']].map(([a,b])=>'<div><span>'+a+'</span><strong>'+b+'</strong></div>').join('')+'</div>'+
 '<div class="cpurow">'+[r.cpu,r.cards[3]].map(d=>'<div><div class="minirow"><span>'+d.name+'</span><span>'+pct(d.ratio)+'</span></div><span class="track"><b class="'+(d.ratio>=.8?'hot':'')+'" style="width:'+Math.min(100,d.ratio*100)+'%"></b></span></div>').join('')+'</div><p class="caption">Fanout and client limits are separate model sweeps at '+fmt(c.nodes)+' peers. Live tests cap both at 8. Disk and restart spikes are unmodeled.</p>';
 $('summary').innerHTML=[['Duration',c.hours+' h'],['Batch payload',fmt(m.payload)+' MiB'],['Samples',fmt(m.samples)],['Periodic restarts',fmt(m.restarts)]].map(([label,val])=>'<div><span>'+label+'</span><strong>'+val+'</strong></div>').join('');
 setChart(c,role);
}
document.addEventListener('click',async e=>{
 const el=e.target.closest('button');if(!el)return;
 const d=el.dataset;
 if(d.transport)update({...current(),transport:d.transport});
 if(d.tab!==undefined){active=+d.tab;update(current())}
 if(d.clone!==undefined){active=1;update({...configs[0]})}
 if(d.scope){scope=d.scope;render()}
 if(d.metric)resourceInfo(d.metric);
 if(d.limits!==undefined)limitsInfo();
 if(d.export!==undefined)exportStats();
 if(d.done!==undefined)$('modal').close();
 if(d.commands!==undefined)commands();
 if(d.model!==undefined)assumptions();
 if(d.copy!==undefined){
   const pre=$('cmd'+d.copy);
   try{
     await navigator.clipboard.writeText(pre.textContent);
     el.innerHTML=icon('check',16)+'Copied';
     setTimeout(()=>el.innerHTML=icon('copy',16)+'Copy',1800);
   }catch{
     const sel=window.getSelection();sel.removeAllRanges();sel.selectAllChildren(pre);
     el.textContent='Selected · copy manually';
   }
 }
 if(el.classList.contains('import')){
   const index=active,target=el.closest('#machine')?'node':'all';
   try{
     const response=await fetch('/api/resources',{headers:{'X-Simulator':'local'},cache:'no-store'});
     if(!response.ok)throw Error();
     const s=await response.json();
     if(!Number.isInteger(s.availableMiB)||s.availableMiB<1)throw Error();
     snapshot={...s,config:index?'B':'A',target};
     const changes=target==='node'?{nodeRam:s.availableMiB,cores:s.cores,cpuLoad:s.cpuLoad}:{ram:s.totalMiB/1024,usedMiB:s.totalMiB-s.availableMiB,cores:s.cores,cpuLoad:s.cpuLoad};
     if(s.fdLimit)changes[target==='node'?'nodeFds':'fds']=s.fdLimit;
     configs[index]=normalize({...configs[index],...changes});render();
     el.nextElementSibling.textContent='Snapshot for '+snapshot.config+' · '+fmt(s.availableMiB)+' MiB available'+(s.fdLimit?' · '+fmt(s.fdLimit)+' open files':' · FD limit unavailable')+'. Verify bandwidth manually.';
   }catch{el.nextElementSibling.textContent='No machine data available. Enter the limits manually.'}
 }
});
render();
document.fonts.ready.then(()=>setChart(current(),roleFor(current())));

import {sweep,sweepReport} from './sweep.mjs';
let running=false,finished=null;
const percent=v=>(v*100).toFixed(2)+'%';
function runUnit(role){
 return role==='all'?'modeled live workers':'peers around one node';
}
function runLabel(r){
 return r.reasons.length?r.reasons.join(' and ')+' reached 80%':'Model ceiling reached below 80%';
}
function banner(point,done){
 $('runstate').hidden=false;
 $('runstate').innerHTML='<strong>'+(done?'Last run · DONE':'Simulating')+'</strong><span>'+fmt(point.peers)+' '+runUnit(done?finished.run.role:roleFor(current()))+'</span><span>RAM '+percent(point.ram)+'</span><span>CPU '+percent(point.cpu)+'</span><span>Modeled · '+rolesText[done?finished.run.role:roleFor(current())]+'</span>'+(done?'<button class="button" id="review">Review run</button>':'');
 if(done)$('review').onclick=()=>{configs[active]={...finished.run.config};scope=finished.run.role==='all'?'all':'node';if(scope==='node')$('role').value=finished.run.role;render();doneModal()};
}
function lockRun(lock){
 running=lock;
 for(const id of ['sidebar','model','inspect','estimates','compare','stats','start','commands','scope','nodebar','footmodel','comparison','cards','limit','notice'])$(id).inert=lock;
 $('start').innerHTML=lock?'Running…':icon('play')+'Run to 80%';
}
function doneModal(){
 const {run:r,saved}=finished;
 const t=capacity(r.config,r.role);
 const plan=stressPlan(r.config);
 show('DONE','<h3>'+fmt(r.last.peers)+' '+runUnit(r.role)+'</h3><p>'+runLabel(r)+'. The simulation stopped.</p><p>Modeled RAM '+percent(r.last.ram)+' · CPU '+percent(r.last.cpu)+'</p><p>'+(r.below===null?'The starting configuration was already at the threshold.':'Last count below 80% for both resources · '+fmt(r.below)+' peers.')+'</p>'+
 '<p>All-budget planning limit · '+count(t)+'<br>Generated soak · '+fmt(plan.env.LIVE_NODES)+' live workers</p>'+
 '<p class="subtle">The sweep uses projected costs. The largest directory test runs separately with '+fmt(Math.max(...plan.directory))+' virtual users.</p>'+
 (r.changes.length?'<p>Adjusted '+r.changes.join(', ')+' to fit 256 starting peers.</p>':'')+
 '<p class="subtle">'+(saved?'Saved simulator.stats beside server.mjs. The local server is still running.':'Requested a simulator.stats download. You can download it again below.')+'</p><button class="button primary" data-done>Review dashboard</button><br><button id="again" class="quiet" style="margin-top:16px">Download simulator.stats</button>');
 $('again').onclick=()=>download(finished.text);
}
function complete(data,auto=true){
 finished=data;
 const {run}=data;
 if(data.snapshot)snapshot=data.snapshot;
 scope=run.role==='all'?'all':'node';
 if(scope==='node')$('role').value=run.role;
 configs[active]={...run.config};render();lockRun(false);banner(run.last,true);
 if(!data.saved&&auto)download(data.text);
 if(auto)doneModal();
}
const headers={'X-Simulator':'local','Content-Type':'application/json'};
$('start').title='Start at 256 peers and increase until modeled RAM or CPU reaches 80%';
$('start').onclick=async()=>{
 if(running)return;
 lockRun(true);
 try{
   const role=roleFor(current()),input={...current()};
   const run=sweep(input,role);
   const step=Math.max(1,Math.ceil(run.path.length/22));
   for(let i=0;i<run.path.length-1;i+=step){
     const point=run.path[i];
     configs[active]={...run.config,nodes:point.peers};render();banner(point,false);
     await new Promise(resolve=>setTimeout(resolve,115));
   }
   let data={run,snapshot,text:sweepReport(run,snapshot),saved:false};
   if(local){
     const response=await fetch('/api/run',{method:'POST',headers,body:JSON.stringify({input,role})});
     if(!response.ok)throw Error('Could not write simulator.stats. Check folder permissions or rerun with the server open.');
     data=await response.json();
   }
   complete(data);
 }catch(e){
   lockRun(false);$('runstate').hidden=true;
   show('Run interrupted','<p>Could not finish or save the run. Check the local server and output folder, then try again.</p>');
 }
};
if(local){
 lockRun(true);
 fetch('/api/state',{headers,cache:'no-store'}).then(r=>r.json()).then(data=>{
   if(data?.run){
     // Start both sides from the same probed host. Later edits stay independent.
     configs[1]=applyPreset(data.run.config,'ten');
     complete(data);
   }else lockRun(false);
 }).catch(()=>{lockRun(false);show('Local state unavailable','<p>Check the terminal for a file or server error.</p>')});
}
