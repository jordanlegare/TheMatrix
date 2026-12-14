import {test} from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync,readFileSync,rmSync,readdirSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {analyzeSoak,formatSoak} from './public/soak.mjs';
import {baseline as b,presets,applyPreset,calculate,capacity,fits,neighbors,normalize,resources,roles,stressPlan,maxFit} from './public/model.mjs';
import {sweep,sweepReport} from './public/sweep.mjs';
import {report} from './public/stats.mjs';
import {makeServer} from './server.mjs';

test('overnight workload, units and scheduling',()=>{
  const m=calculate(b);
  assert.deepEqual([m.links,m.endpoints,m.degree,m.sockets],[2048,4096,16,512]);
  assert.deepEqual([m.samples,m.restarts,m.payload],[960,3,120]);
  assert.deepEqual([m.demand,m.capacity,m.saturation],[64,256,.25]);
  assert.ok(Math.abs(m.bandwidth-155.189248)<1e-8);
  assert.equal(m.memory,(4096+256+26+32+8)/1024);
  assert.equal(calculate({...b,restart:0}).restarts,0);
  assert.equal(calculate({...b,sample:59}).samples,489);
  assert.equal(resources(b).files.used,4656);
  assert.equal(resources({...b,transport:'quic'}).files.used,560);
});
test('ring formula matches explicit deduplication, including dense graphs',()=>{
  for(let n=2;n<40;n++)for(let fanout=1;fanout<n;fanout++){
    const edges=new Set();
    for(let i=0;i<n;i++)for(let k=1;k<=fanout;k++){
      const j=(i+k)%n;
      edges.add(Math.min(i,j)+'-'+Math.max(i,j));
    }
    const c=normalize({nodes:n,fanout}),m=calculate(c);
    assert.equal(m.links,edges.size);
    const links=neighbors(c,n-1);
    assert.equal(links.length,m.degree);
    assert.ok(!links.includes(n-1));
  }
  assert.deepEqual(roles(b,1),['Relay','Transfer client']);
  assert.ok(neighbors({...b,nodes:1e6},999999).includes(0));
});
test('runner mapping keeps virtual milestones distinct and bounds all live settings',()=>{
  const plan=stressPlan(b);
  assert.deepEqual(plan.env,{USERS:0,TRANSFER_CYCLES:5,ACTIVITY_INTERVAL_SECS:900,LIVE_NODES:256,FANOUT:8,TRANSPORT:'tcp',TRANSFER_CLIENTS:8,RELAY_NODES:2,FILE_MIB:15,HOURS:8,SAMPLE_SECS:30,RESTART_EVERY_SECS:7200});
  assert.equal(plan.command.split('\n').length,13);
  const huge=stressPlan({...b,users:1e6,nodes:1e6,relays:1000,clients:500,fanout:42,transport:'quic'});
  assert.deepEqual(huge.env,{...plan.env,USERS:1e6,RELAY_NODES:255,TRANSPORT:'quic'});
  assert.equal(huge.changes.length,4);
  assert.equal(stressPlan({nodes:2}).env.FANOUT,1);
  assert.equal(stressPlan({...b,transport:'x; echo test'}).env.TRANSPORT,'tcp');
  assert.equal(stressPlan({...b,nodes:10000}).env.USERS,0);
});
test('zero relay slots, no demand, no-fit and ceiling cases',()=>{
  const none={...b,relays:0};
  assert.equal(calculate(none).saturation,Infinity);
  assert.equal(capacity(none).limit,null);
  assert.equal(calculate({...none,share:0}).saturation,0);
  assert.equal(maxFit(none,'all','clients'),0);
  assert.equal(capacity(none).machine.limit,755);
  assert.equal(capacity({...b,known:0},'peer').limit,1e6);
  assert.equal(resources(b,'seedRelay').assigned,32);
  assert.equal(resources(b,'client').transfers,1);
  assert.equal(resources(b,'seed').transfers,8);
  assert.equal(resources(b,'peer').files.used,50);
});
test('last fit and first breach at a fixed reserve',()=>{
  assert.equal(capacity(b).limit,755);
  for(const role of ['all','seedRelay','seed','relay','peer','client']){
    for(const c of [b,{...b,slots:32},{...b,cores:1},{...b,sockets:100},{...b,ram:.1}]){
      const t=capacity(c,role);
      if(t.limit)assert.ok(fits({...c,nodes:t.limit},role));
      if(t.first)assert.ok(!fits({...c,nodes:t.first},role));
    }
  }
});
test('first RAM or CPU reading at 80%, including exact equality and start/ceiling cases',()=>{
  const ram=sweep(b);
  assert.equal(ram.last.peers,756);
  assert.equal(ram.below,755);
  assert.deepEqual(ram.reasons,['RAM']);
  const cpu=sweep({...b,cores:2,cpuPeer:4,cpuLink:0,cpuMbps:0});
  assert.equal(cpu.last.peers,400);
  assert.equal(cpu.last.cpu,.8);
  assert.equal(cpu.below,399);
  assert.deepEqual(cpu.reasons,['CPU']);
  assert.equal(sweep({...b,cpuLoad:80}).below,null);
  assert.deepEqual(sweep({...b,cpuLoad:80,ram:2}).reasons,['RAM','CPU']);
  const ceiling=sweep({...b,known:0},'peer');
  assert.equal(ceiling.last.peers,1e6);
  assert.deepEqual(ceiling.reasons,[]);
  for(const run of [ram,cpu,ceiling]){
    assert.equal(run.path[0].peers,256);
    assert.ok(run.path.slice(1).every((v,i)=>v.peers>run.path[i].peers));
    assert.ok(run.path.slice(0,-1).every(v=>v.ram<.8&&v.cpu<.8));
    assert.match(sweepReport(run),/DONE/);
  }
});
test('large configurations and comparison export retain their own settings',()=>{
  const c=normalize({...b,users:1e6,nodes:1e6,fanout:256,clients:999999,relays:80000});
  assert.equal(calculate(c).links,256000000);
  const text=report([b,c],'all');
  assert.match(text,/CONFIG A/);assert.match(text,/CONFIG B/);
  assert.match(text,/THEMATRIX_STRESS_USERS=1000000/);
  assert.doesNotMatch(text,/undefined|NaN/);
  assert.deepEqual(sweep(c).changes,['fanout','relays','clients']);
});
test('loopback server saves, stops, serves static files and preserves the final state',async t=>{
  const dir=mkdtempSync(join(tmpdir(),'thematrix-sim-'));
  const file=pathToFileURL(join(dir,'simulator.stats'));
  const server=await makeServer({file,auto:false});
  t.after(()=>{server.close();server.closeAllConnections();rmSync(dir,{recursive:true,force:true})});
  await new Promise(resolve=>server.listen(0,'127.0.0.1',resolve));
  const url='http://127.0.0.1:'+server.address().port;
  const headers={'X-Simulator':'local'};
  const request=async(path,options={})=>fetch(url+path,{headers,...options});
  const ready=server.startSweep();
  const state=await (await request('/api/state')).json();
  await ready;
  assert.equal(state.saved,true);
  assert.equal(state.run.path[0].peers,256);
  assert.equal(readFileSync(file,'utf8'),state.text);
  assert.match(await (await request('/')).text(),/data-local/);
  assert.equal((await request('/app.mjs')).status,200);
  assert.equal((await request('/server.mjs')).status,404);
  assert.equal((await request('/simulator.stats')).status,404);
  assert.equal((await request('/api/state',{headers:{}})).status,403);
  assert.equal((await request('/api/run',{method:'POST',headers:{...headers,origin:'http://example.com'}})).status,403);
  const rerun=await request('/api/run',{method:'POST',body:JSON.stringify({input:b,role:'all'})});
  assert.equal(rerun.status,200);
  const data=await rerun.json();
  assert.equal(readFileSync(file,'utf8'),data.text);
  assert.equal(data.run.last.peers,756);
  assert.deepEqual(readdirSync(dir),['simulator.stats']);
  assert.deepEqual(await (await request('/api/state')).json(),data);
});

test('script profiles separate the virtual population from the live workload',()=>{
  for(const [name,core] of [['large',false],['core',true]]){
    const c=applyPreset({...b,ram:96,usedMiB:72,cores:20,baseMiB:11},name);
    assert.equal(c.ram,96);
    assert.equal(c.usedMiB,72);
    assert.equal(c.cores,20);
    assert.equal(c.baseMiB,11);
    const {env,command,changes}=stressPlan(c);
    assert.equal(env.USERS,60000);
    assert.equal(env.LIVE_NODES,256);
    assert.equal(env.RELAY_NODES,16);
    assert.equal(env.TRANSFER_CYCLES,32);
    assert.equal(env.ACTIVITY_INTERVAL_SECS,900);
    assert.equal(c.nodes,256);
    assert.equal(calculate(c).sockets,512);
    assert.equal(calculate(c).links,2048);
    assert.equal(roles(c,1).includes('Relay'),!core);
    assert.match(command,core?/--bin stress-core$/:/-- --swarm-stress$/);
    assert.deepEqual(changes,[]);
    const quic=applyPreset(b,name+'Quic');
    assert.equal(stressPlan(quic).env.USERS,0);
    assert.equal(stressPlan(quic).env.TRANSPORT,'quic');
    assert.equal(quic.relays,16);
    assert.equal(quic.runner,c.runner);
    assert.equal(stressPlan(sweep(c).config).env.USERS,60000);
  }
});
test('changing virtual users never multiplies live costs or shifts the cutoff',()=>{
  const c=presets.large, million={...c,users:1000000};
  assert.deepEqual(resources(c),resources(million));
  assert.deepEqual(sweep(c).path,sweep(million).path);
  assert.equal(capacity(c).limit,capacity(million).limit);
  const projected={...c,nodes:3263};
  assert.equal(stressPlan(projected).env.USERS,60000);
  assert.equal(stressPlan(projected).env.LIVE_NODES,256);
  assert.match(report([projected],'all'),/60000 virtual users/);
  assert.match(report([projected],'all'),/256 live workers/);
  assert.match(sweepReport(sweep(c)),/live workers/);
  assert.equal(normalize({users:1}).users,0);
});
const header='sample,elapsed_secs,event,node_count,relay_role_nodes,rss_mib,anonymous_rss_mib,file_rss_mib,rss_high_water_mib,open_fds,active_downloads';
const log=(values)=>[header,...values.map((v,i)=>[i+1,i*30,'sample',256,16,v,v-10,10,9999,100,0].join(','))].join('\r\n');
test('soak summary uses actual current RSS, ignores restarts and reports sample 5 growth',()=>{
  const csv=log(Array.from({length:21},(_,i)=>100+5*i)).replace('12,330,sample','11,320,restart,256,16,,,,,,\n12,330,sample');
  const s=analyzeSoak(csv);
  assert.equal(s.samples,21);
  assert.equal(s.restarts,1);
  assert.equal(s.elapsed,600);
  assert.equal(s.metrics.rss_mib.max,200);
  assert.equal(s.metrics.rss_mib.baseline,120);
  assert.equal(s.metrics.rss_mib.last,200);
  assert.equal(s.metrics.anonymous_rss_mib.growth,80);
  assert.equal(s.metrics.open_fds.growth,0);
  assert.equal(s.metrics.file_rss_mib.growth,0);
  assert.deepEqual(s.floors,[120,140,160,180]);
  assert.match(formatSoak(s),/2.00×/);
  assert.match(formatSoak(s),/heap profile/i);
});
test('completed soak logs end with a summary row with no RSS observation',()=>{
  const full=log([100,105,108,107,104,110])+'\n6,180,complete,256,16,,,,,,\n';
  const s=analyzeSoak(full);
  assert.equal(s.complete,true);
  assert.equal(s.samples,6);
  assert.equal(s.metrics.rss_mib.last,110);
  assert.equal(s.metrics.rss_mib.growth,6);
  assert.match(formatSoak(s),/Completion row present/);
  assert.throws(()=>analyzeSoak(full+'7,210,sample,256,16,115,105,10,9999,100,0'));
  assert.throws(()=>analyzeSoak(full.replace('6,180','1,180')));
});
test('short, missing, malformed and mixed-run soak data are handled explicitly',()=>{
  const early=analyzeSoak(log([30,40,50]));
  assert.equal(early.metrics.rss_mib.growth,null);
  assert.equal(early.floors,null);
  assert.equal(early.complete,false);
  assert.throws(()=>analyzeSoak('milestone,passed\n60000,true'));
  assert.throws(()=>analyzeSoak(log([100,130]).replace('130','')));
  assert.throws(()=>analyzeSoak(log([100,130]).replace('2,30,sample','1,0,sample')));
  assert.throws(()=>analyzeSoak(log([100,130]).replace('256,16','42,2')));
  const flat=analyzeSoak(log([10,20,30,35,...Array(32).fill(40)]));
  assert.deepEqual(flat.floors,[40,40,40,40]);
  assert.equal(flat.metrics.rss_mib.growth,0);
});

test('modern logs separate requested heap, cycle schedule and time since last cycle',()=>{
  const input=log(Array.from({length:24},(_,i)=>100+i)).split('\r\n').map((line,i)=>
    line+','+(i===0?'runner,transport,file_mib,transfer_clients,cycle_cap,activity_interval_secs,cycles_scheduled,cycles_completed,rust_live_bytes,rust_peak_bytes,directory_overdue':
    'swarm-stress,tcp,15,8,32,900,32,'+(i<8?1:2)+',1048576,3145728,1')).join('\n');
  const s=analyzeSoak(input);
  assert.equal(s.metrics.rust_live_bytes.last,1);
  assert.equal(s.metrics.rust_peak_bytes.max,3);
  assert.equal(s.profile.scheduled,32);
  assert.equal(s.tail.seconds,480);
  assert.deepEqual(s.heapFloors,[1,1,1,1]);
  assert.match(formatSoak(s),/2\/32 scheduled/);
  assert.match(formatSoak(s),/live-workers.csv/);
  assert.throws(()=>analyzeSoak(input.replace('tcp','quic')));
  assert.throws(()=>analyzeSoak(input.replace('900,32,1','900,32,33')));
});
