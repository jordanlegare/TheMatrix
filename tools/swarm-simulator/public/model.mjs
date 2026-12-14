// Pure planning model. Only the topology and CLI constraints are tied to the runner.
export const baseline = Object.freeze({
  nodes:256, users:0, runner:'swarm', cycles:5, interval:900, fanout:8, transport:'tcp', clients:8, file:15,
  hours:8, sample:30, restart:7200, relays:2, slots:128, share:25,
  sockets:2048, bandwidth:1000, ram:16, fds:65535, reserve:20, nodeLinks:64, nodeRam:512, nodeBw:250, nodeFds:1024, openFiles:32,
  cores:8,cpuLoad:0,usedMiB:0,cpuPeer:3,cpuLink:50,cpuMbps:1,baseMiB:16, recordKiB:4, known:10, endpointKiB:64, bufferMiB:2, window:10, overhead:10, idleKiB:1
});
// The launchers request the extra directory tier only on TCP. Each process
// starts its live workers after completing all requested directory tiers.
const tcp = {...baseline,users:60000,relays:16,cycles:32};
const quic = {...tcp,users:0,transport:'quic'};
export const presets = {
  overnight: baseline,
  small: {...baseline,nodes:32,fanout:4,clients:4,hours:1,restart:0,file:1},
  ten: {...baseline,nodes:10000},
  large: tcp, largeQuic: quic,
  core: {...tcp,runner:'core'}, coreQuic: {...quic,runner:'core'}
};
// Changing the workload must preserve the host probe and calibrated costs.
const workloadKeys = ['nodes','users','runner','cycles','interval','fanout',
  'transport','clients','file','hours','sample','restart','relays'];
export function applyPreset(current,name){
  const next={...current};
  for(const key of workloadKeys)next[key]=presets[name][key];
  return normalize(next);
}
export function presetName(config){
  return Object.keys(presets).find(name=>workloadKeys.every(k=>presets[name][k]===config[k]))||'custom';
}
export function isRelay(c,id){
  if(c.runner!=='core')return id<c.relays;
  // See src/stress_core.rs::relay. Keep the first consumer a mobile client.
  const first=Math.min(Math.max(c.fanout,2),c.nodes-c.relays+1);
  return c.relays>0&&(id===0||(id>=first&&id<first+c.relays-1));
}
export const limits = {
  users:[0,1e6],cycles:[1,1000],interval:[0,604800],
  nodes:[2,1e6],fanout:[1,256],clients:[1,1e6-1],file:[1,32],
  hours:[1,168],sample:[1,3600],restart:[0,604800],
  relays:[0,1e6-1],slots:[0,1e6],share:[0,100],
  fds:[1,1e9],reserve:[0,90],nodeLinks:[1,1e6],nodeRam:[1,1e9],nodeBw:[1,1e9],nodeFds:[1,1e9],openFiles:[0,1e6],sockets:[1,1e8],bandwidth:[1,1e9],ram:[0.001,1e7],
  cores:[0.01,100000],cpuLoad:[0,100],usedMiB:[0,1e10],cpuPeer:[0,100000],cpuLink:[0,1e6],cpuMbps:[0,1e6],recordKiB:[0,65536],known:[0,100],baseMiB:[1,65536],endpointKiB:[0,65536],bufferMiB:[0,65536],
  window:[1,86400],overhead:[0,100],idleKiB:[0,65536]
};
export function bounds(config,key){
  const [min,max]=limits[key];
  return [min,['clients','fanout','relays'].includes(key)? Math.min(max, config.nodes-1) :max];
}
export function normalize(raw={}){
  const config={...baseline};
  for(const key of Object.keys(limits)){
    const [lo,hi]=bounds(config,key);
    const parsed=Number(raw[key]);
    const v=Number.isFinite(parsed)?parsed:baseline[key];
    config[key]=Math.min(hi,Math.max(lo,key==="ram"?Math.round(v*1024)/1024:
      ["cpuLoad","cores","cpuPeer","cpuMbps"].includes(key)?Math.round(v*100)/100:Math.round(v)));
  }
  if(config.users===1)config.users=0;
  config.runner=raw.runner==='core'?'core':'swarm';
  config.transport=raw.transport==='quic'?'quic':'tcp';
  return config;
}
export function neighbors(config,id){
  const {nodes,fanout}=config, ids=new Set();
  for(let i=1;i<=fanout;i++){
    ids.add((id+i)%nodes);
    ids.add((id-i+nodes)%nodes);
  }
  return [...ids];
}
export function roles(c,id){
  const result=[];
  if(isRelay(c,id))result.push('Relay');
  if(id===0)result.push('Seed');
  if(id>=1 && id<=c.clients)result.push('Transfer client');
  return result.length?result:['Peer'];
}
export function calculate(c){
  // src/stress.rs inserts both directions for each forward ring offset, deduplicated.
  const degree=Math.min(c.nodes-1,2*c.fanout);
  const endpoints=c.nodes*degree, links=endpoints/2;
  const demand=Math.ceil((c.nodes-c.relays)*c.share/100);
  const capacity=c.relays*c.slots;
  const saturation=capacity?demand/capacity:demand?Infinity:0;
  const sockets=2*c.nodes;
  const payload=c.clients*c.file;
  const dataMbps=payload*2**20*8/1e6/c.window*(1+c.overhead/100)*(1+c.share/100);
  const idleMbps=links*c.idleKiB*1024*8/1e6;
  const bandwidth=dataMbps+idleMbps;
  const nodeMemory=c.nodes*c.baseMiB, linkMemory=endpoints*c.endpointKiB/1024;
  const transferMemory=2*c.clients*Math.min(c.file,c.bufferMiB);
  const knownPeers=Math.max(degree,Math.ceil((c.nodes-1)*c.known/100));
  const directoryMemory=knownPeers*c.recordKiB*c.nodes/1024;
  const forwardedMemory=c.relays?2*Math.ceil(c.clients*c.share/100)*Math.min(c.file,c.bufferMiB):0;
  const memory=(nodeMemory+linkMemory+transferMemory+directoryMemory+forwardedMemory)/1024;
  const samples=Math.ceil(c.hours*3600/c.sample);
  const restarts=c.restart?Math.floor((c.hours*3600-1)/c.restart):0;
  return {degree,endpoints,links,forwardedMemory,demand,capacity,saturation,sockets,payload,dataMbps,idleMbps,
    bandwidth,knownPeers,directoryMemory,nodeMemory,linkMemory,transferMemory,memory,samples,restarts,
    ratios:[saturation,sockets/c.sockets,bandwidth/c.bandwidth,memory/c.ram]};
}
export function stressPlan(input){
  const c=normalize(input);
  const live=Math.min(c.nodes,256);
  const f=Math.min(c.fanout,8);
  const clients=Math.min(c.clients,f);
  const relays=Math.min(c.relays,live-1);
  const changes=[];
  if(c.nodes>live)changes.push(c.nodes.toLocaleString('en-US')+' modeled nodes → '+live+' live workers');
  if(f!==c.fanout)changes.push('fanout '+c.fanout+' → '+f);
  if(clients!==c.clients)changes.push('transfer clients '+c.clients+' → '+clients);
  if(relays!==c.relays)changes.push('relay nodes '+c.relays+' → '+relays);
  const env={
    USERS:c.users,
    LIVE_NODES:live,FANOUT:f,TRANSPORT:c.transport,TRANSFER_CLIENTS:clients,
    RELAY_NODES:relays,FILE_MIB:c.file,TRANSFER_CYCLES:c.cycles,ACTIVITY_INTERVAL_SECS:c.interval,HOURS:c.hours,SAMPLE_SECS:c.sample,RESTART_EVERY_SECS:c.restart
  };
  const command=Object.entries(env).map(([k,v])=>'THEMATRIX_STRESS_'+k+'='+v+' '+String.fromCharCode(92)+'\n').join('')+
    (c.runner==='core'
      ?'cargo run --locked --release --no-default-features -p thematrix-ffi --features stress-core --bin stress-core'
      :'cargo run --release --no-default-features --features swarm-stress -- --swarm-stress');
  const directory=[10,100,1000,10000];
  if(c.users&&!directory.includes(c.users))directory.push(c.users);
  return {env,command,changes,directory};
}

// Each ratio has a named denominator. No OS values are inferred in the browser.
export function resources(c,role='all'){
  const m=calculate(c);
  const total=role==='all', relay=role==='relay'||role==='seedRelay';
  const transfers=total?c.clients*2:role==='seed'||role==='seedRelay'?c.clients:role==='client'?1:0;
  const forwarded=!relay||!c.relays?0:Math.ceil(c.clients*c.share/(100*c.relays));
  const assigned=!c.relays?m.demand:Math.ceil(m.demand/c.relays);
  const mem=total?m.memory+c.usedMiB/1024:c.baseMiB+m.directoryMemory/c.nodes+m.degree*c.endpointKiB/1024+
    (transfers+2*forwarded)*Math.min(c.file,c.bufferMiB);
  const mbps=total?m.bandwidth:m.degree*c.idleKiB*1024*8/1e6+
      (transfers+2*forwarded)*c.file*2**20*8/1e6/c.window*(1+c.overhead/100);
  const fds=c.openFiles+(total?m.sockets:2)+(c.transport==='tcp'?(total?m.endpoints:m.degree):0)+transfers;
  const data=(key,name,used,max,unit,ic)=>({key,name,used,max,unit,ic,ratio:max?used/max:used?Infinity:0});
  const reservations=data('relay',total?'Relay saturation':'Relay slots',total?m.demand:assigned,total?m.capacity:c.slots,'slots','relay');
  const links=data('links','Connections',m.degree,c.nodeLinks,'links','nodes');
  const files=data('fds','Open files',fds,total?c.fds:c.nodeFds,'FDs','sockets');
  const cards=[
    total||relay?reservations:links,
    total?data('sockets','Listeners',m.sockets,c.sockets,'sockets','sockets'):files,
    data('band','Bandwidth',mbps,total?c.bandwidth:c.nodeBw,'Mbps','band'),
    data('ram','Memory',mem,total?c.ram:c.nodeRam,total?'GiB':'MiB','ram')
  ];
  const cpuCost=((total?c.nodes:1)*(c.cpuPeer+m.degree*c.cpuLink/1000)+mbps*c.cpuMbps)/1000;
  const cpu=data('cpu','CPU',cpuCost+c.cores*c.cpuLoad/100,c.cores,'cores','ram');
  const rows=[...cards,cpu];
  if(total)rows.push(files);
  else if(relay)rows.push(links);
  rows.sort((a,b)=>b.ratio-a.ratio);
  return {cards,rows,cpu,m,transfers,forwarded,files,links,assigned};
}
export function fits(c,role){
  return resources(c,role).rows.every(d=>d.ratio<=1-c.reserve/100);
}
export function maxFit(c,role,key){
  let [lo,hi]=bounds(c,key),best=0;
  // Each resource is nondecreasing over this sweep. No coupled adjustment.
  while(lo<=hi){
    const mid=Math.floor((lo+hi)/2);
    if(fits({...c,[key]:mid},role)){best=mid;lo=mid+1}
    else hi=mid-1;
  }
  return best;
}

// Keep the configured roles/concurrency intact while varying N. Each cost is monotone.
export function capacity(c,role='all',margin=c.reserve){
  const min=Math.max(c.clients,c.fanout,c.relays)+1, ceiling=1e6,allowed=1-margin/100;
  const rows=n=>resources({...c,nodes:n},role).rows;
  const constraints=rows(min).map(row=>{
    const ratio=n=>rows(n).find(r=>r.key===row.key).ratio;
    let hi=ceiling,lo=min,best=null;
    while(lo<=hi){
      const mid=Math.floor((lo+hi)/2);
      if(ratio(mid)<=allowed){best=mid;lo=mid+1}
      else hi=mid-1;
    }
    const first=best===ceiling?null:best===null?min:best+1;
    return {...row,limit:best,first};
  }).sort((a,b)=>(a.limit??0)-(b.limit??0));
  const restrict=list=>{
    const {limit,first}=list[0];
    return {limit,first,causes:first===null?[]:list.filter(d=>d.limit===limit).map(d=>d.name),
      atLimit:limit===null?[]:rows(limit),exceeded:first?rows(first).filter(d=>d.ratio>allowed):[]};
  };
  return {...restrict(constraints),machine:restrict(constraints.filter(d=>!['relay','links'].includes(d.key))),
    constraints,min,ceiling,margin};
}
