import {resources,capacity,stressPlan,maxFit} from './model.mjs';
export const rolesText={all:'All live workers on one host',seedRelay:'One node (seed + relay)',seed:'One node (seed)',relay:'One node (relay)',client:'One node (transfer client)',peer:'One ordinary node'};
export const explain=[
  ['Topology','Each node links to the next F peers on a ring. Both directions count toward degree, capped at N − 1. Unique links = N × degree ÷ 2. The stress log sums both endpoints. Peer 0 seeds, IDs 1 through C receive transfers, and the relay assignments follow the selected runner. Roles can overlap. The graph samples up to 600 peers and 6,000 links plus selected neighbors. Locations are illustrative.'],
  ['Relay reservations','Each non-relay has the selected probability of needing one slot. Round total demand up, then divide by relay count and round up for a single relay. Slot capacity = relay count × slots per relay. This assumes balanced demand and excludes admission rates, circuit limits, expiry and churn. With no relays, set relay share to zero for a direct-only model.'],
  ['Listeners and open files','Count one required IPv4 TCP socket and one UDP socket per node for either transport. TCP adds one descriptor per connection endpoint. QUIC shares the UDP listener. Add one file per active transfer endpoint plus the fixed open-file allowance per process. Excludes IPv6, transient restart overlap and port collisions.'],
  ['Bandwidth','One batch sends clients × file MiB over the target window, plus protocol overhead. Each relayed transfer adds one network hop using the relay share. Add background KiB/s per link. The whole swarm counts each hop once. A single node counts ingress plus egress, with two legs per forwarded transfer rounded up per relay. Mbps uses decimal megabits. Loopback traffic may never reach a physical interface.'],
  ['Memory','Per node, add base memory, KiB per link endpoint and KiB per known peer. Known peers = the larger of degree or the rounded-up visible share of all other peers. Add two buffers per transfer, each capped at file size. If relay servers are present, budget two extra buffers per forwarded transfer, rounding the number of forwarded transfers up. These costs are editable planning assumptions, not measured RSS.'],
  ['Planning limit','Hold fanout, clients, relay count and budgets fixed. Search from one more than the largest of those counts up to 1,000,000 peers. The last count within every budget after the reserve is the planning limit. Machine-only limits omit relay slots and the configured link cap. A flat cost can remain within budget throughout the range. The zero-reserve result still depends on the same estimates.'],
  ['Scope and uncertainty','The All workers view models live runtimes sharing one host. One node models only the selected role in a larger swarm. Directory tests do not launch one runtime per virtual peer. Uncalibrated CPU costs, encryption, disk throughput, kernel queues, NAT behavior, memory growth, reconnect bursts and uneven relay load can lower actual capacity. Calibrate against local measurements before relying on a limit.'],
  ['CPU and the 80% run','CPU demand = baseline load + base millicores per runtime + microcores per endpoint + millicores per Mbps. 1,000 millicores = one logical core. The local auto-run takes a short machine snapshot once. The hosted version uses entered budgets. Whole-swarm RAM includes existing host usage. Single-node RAM uses a separate available budget. Run to 80% starts at 256 and stops at the first modeled RAM or CPU value at or above 80%, even if another budget was exceeded earlier. The editable reserve separately governs planning limits. This does not allocate the projected RAM or launch peers.'],
  ['Schedule','Sample at time zero and every interval before the end. Count periodic restarts strictly before the end, excluding separate recovery checks. Actual work can delay or skip events. Duration affects these counts, not instantaneous demand.']
];
export const labels={users:'Requested virtual users (0 = built-in tiers)',runner:'Runner',cycles:'Transfer cycle cap',interval:'Activity interval (s)',cpuPeer:'Base CPU per node (millicores)',cpuMbps:'CPU per Mbps (millicores)',cpuLink:'CPU per endpoint (microcores)',cores:'CPU cores',usedMiB:'Other host RAM (MiB)',cpuLoad:'Other CPU load (%)',nodes:'Modeled live peers',fanout:'Connection fanout',clients:'Transfer clients',transport:'Transport',file:'File (MiB)',hours:'Duration (h)',sample:'Sample interval (s)',restart:'Restart interval (s, 0 = off)',relays:'Relay nodes',slots:'Slots per relay',share:'Relay share (%)',sockets:'Listener socket budget',bandwidth:'Swarm bandwidth (Mbps)',ram:'Host memory (GiB)',fds:'Host open files',reserve:'Reserve (%)',nodeLinks:'Node link cap',nodeRam:'Node memory (MiB)',nodeBw:'Node bandwidth (Mbps)',nodeFds:'Node open files',openFiles:'Other open files',baseMiB:'Base per node (MiB)',recordKiB:'Known peer (KiB)',known:'Visible peers (%)',endpointKiB:'Link endpoint (KiB)',bufferMiB:'Transfer buffer (MiB)',window:'Transfer window (s)',overhead:'Protocol overhead (%)',idleKiB:'Idle per link (KiB/s)'};
const val=v=>Number.isFinite(v)?Number(v.toFixed(6)).toString():'no capacity';
function stat(row){
  return row.name+' = '+val(row.used)+' / '+val(row.max)+' '+row.unit+
    ' | load '+(Number.isFinite(row.ratio)?val(100*row.ratio)+'%':'no capacity')+' | remaining '+val(row.max-row.used)+' '+row.unit;
}
function threshold(t){
  return (t.limit===null?'none fit':t.limit===1000000?'>=1000000 peers (model ceiling)':t.limit+' peers')+
  (t.first?' | first out of budget at '+t.first+' | '+t.causes.join(', '):'');
}
export function report(configs,role,snapshot=null){
 const lines=['TheMatrix  /  simulator.stats',new Date().toISOString(),
  'MODELED ESTIMATES ONLY. No stress test or production benchmark was run.',
  'Selected view = '+rolesText[role],
  snapshot?'Last local OS snapshot (budget reference only, editable afterwards) = '+JSON.stringify(snapshot):
  'No measured machine data imported. Check the budgets against your machine.'];
 for(const [i,c] of configs.entries()){
   const plan=stressPlan(c);
   lines.push('','=== CONFIG '+(i?'B':'A')+' ===',
     'Directory stage = '+plan.directory.join(', ')+' virtual users (separate topology and pagination tests)',
     'Runner live stage = '+plan.env.LIVE_NODES+' live workers including '+plan.env.RELAY_NODES+' relays',
     'All limits below apply to the live model only. Virtual stage RSS is separate and unmodeled.',
     'No soak duration or memory growth is inferred from the CPU/RAM sweep.');
   for(const scope of new Set([role,'all',role==='all'?(c.relays?'seedRelay':'seed'):role])){
     const view=(!c.relays&&scope==='seedRelay')?'seed':(!c.relays&&scope==='relay')?'peer':scope;
     const r=resources(c,view),m=r.m,t=capacity(c,view),raw=capacity(c,view,0);
     lines.push('',rolesText[view],'Requested = '+c.nodes+' peers | '+(r.rows[0].ratio<=1-c.reserve/100?'within modeled reserve':'over planning limit'),
       'Planning limit ('+c.reserve+'% reserved) = '+threshold(t),
       'Machine budgets only ('+c.reserve+'% reserved) = '+threshold(t.machine),
       'Full budgets (0% reserved) = '+threshold(raw),
       'Full machine budgets only = '+threshold(raw.machine),
       'Minimum feasible topology = '+t.min+' peers',
       'Projected resources',...r.rows.map(stat),
       'Per-budget planning limits',...t.constraints.map(x=>x.name+' = '+(x.limit===null?'none fit':x.limit===1e6?'>=1000000':x.limit)),
       'Separate sweeps at requested size (0 means no fit): fanout up to '+maxFit(c,view,'fanout')+' within model range 1..256, clients up to '+maxFit(c,view,'clients')+' within 1..N-1');
     if(t.limit!==null){
       const at=resources({...c,nodes:t.limit},view);
       lines.push('At planning limit: '+at.m.links+' swarm links, '+at.m.degree+' neighbors per node',...t.atLimit.map(stat));
     }
     if(t.first!==null)lines.push('First resource breaches at '+t.first+' peers',...t.exceeded.map(stat));
     lines.push('Overlay links = '+m.links+' | endpoints = '+m.endpoints+' | degree = '+m.degree+' | known peers per node = '+m.knownPeers,
     'Batch payload = '+m.payload+' MiB | nominal samples = '+m.samples+' | periodic restarts = '+m.restarts);
   }
   lines.push('','Inputs and assumptions',...Object.entries(c).map(([key,v])=>labels[key]+' = '+v),
    '','Stress command (check runner limits and available resources before running)',
    plan.changes.length?'Runner adjustments: '+plan.changes.join(', '):'Live settings within runner input bounds.',
    'USERS controls the virtual stage only. The command does not set cost assumptions, relay slots or budgets.',plan.command);
 }
 lines.push('','MODEL NOTES',...explain.map(pair=>pair.join(' — ')),
 'Implementation references: jordanlegare/TheMatrix, src/stress.rs, src/config.rs, src/dht.rs','');
 return lines.join('\n');
}
