import {normalize,resources,capacity,stressPlan} from './model.mjs';
import {report,rolesText} from './stats.mjs';
export function sweep(input,role='all'){
 const config=normalize({...input,nodes:256});
 const changes=['fanout','relays','clients'].filter(k=>config[k]!==input[k]&&input[k]!==undefined);
 const row=n=>{
   const r=resources({...config,nodes:n},role);
   return {peers:n,ram:r.cards[3].ratio,cpu:r.cpu.ratio};
 };
 const hit=p=>p.ram>=.8||p.cpu>=.8;
 const path=[row(256)];
 let last=path[0];
 while(!hit(last)&&last.peers<1e6){
   let lo=last.peers+1,hi=Math.min(1e6,Math.ceil(last.peers*1.06));
   if(hit(row(hi))){
     while(lo<hi){
       const mid=Math.floor((lo+hi)/2);
       if(hit(row(mid)))hi=mid;else lo=mid+1;
     }
     if(lo>last.peers+1)path.push(row(lo-1));
   }
   last=row(hi);path.push(last);
 }
 const reasons=[last.ram>=.8?'RAM':'',last.cpu>=.8?'CPU':''].filter(Boolean);
 return {role,config:{...config,nodes:last.peers},path,last,changes,reasons,
    below:reasons.length?(last.peers===256?null:last.peers-1):last.peers};
}
export function sweepReport(run,snapshot){
 const p=v=>(v*100).toFixed(5)+'%';
 const fit=capacity(run.config,run.role);
 const plan=stressPlan(run.config);
 const previous=run.below===null?'none at or above 256':run.below;
 return ['TheMatrix  /  simulator.stats  /  DONE','MODELED RAM AND CPU SWEEP — '+rolesText[run.role],
 'This is a projected threshold, not measured capacity.',
 'Directory tiers = '+plan.directory.join(', ')+' virtual users',
 'Generated live stage = '+plan.env.LIVE_NODES+' live workers',
 'Planning limit including all budgets = '+(fit.limit===null?'no fit':fit.limit+' peers')+' ('+fit.margin+'% reserve)',
 'Started = 256 peers','Stopped = '+run.last.peers+' peers',
 'Reason = '+(run.reasons.length?run.reasons.join(' + ')+' reached 80%':'1,000,000-peer model ceiling reached below 80%'),
 'Last peer count below 80% RAM and CPU = '+previous,
 'Projected RAM = '+p(run.last.ram)+' | projected CPU = '+p(run.last.cpu),
 'Virtual users do not consume live-worker budgets. 6% steps with integer refinement at the threshold. No real swarm created.',
 'Other constraints are reported separately. The 80% sweep does not enforce them.',
 ...(run.changes.length?['Clamped to 255 at start: '+run.changes.join(', ')]:[]),
 '','peers,modeled_ram_percent,modeled_cpu_percent',
 ...run.path.map(v=>[v.peers,(v.ram*100).toFixed(5),(v.cpu*100).toFixed(5)].join(',')),
 '',report([run.config],run.role,snapshot)].join('\n');
}
