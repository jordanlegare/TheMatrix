import {test} from 'node:test';
import assert from 'node:assert/strict';
import {mkdtempSync,readFileSync,rmSync,readdirSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {baseline as b,calculate,capacity,fits,neighbors,normalize,resources,roles,stressPlan,maxFit} from './public/model.mjs';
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
  assert.deepEqual(plan.env,{LIVE_NODES:256,FANOUT:8,TRANSPORT:'tcp',TRANSFER_CLIENTS:8,RELAY_NODES:2,FILE_MIB:15,HOURS:8,SAMPLE_SECS:30,RESTART_EVERY_SECS:7200});
  assert.equal(plan.command.split('\n').length,10);
  const huge=stressPlan({...b,nodes:1e6,relays:1000,clients:500,fanout:42,transport:'quic'});
  assert.deepEqual(huge.env,{...plan.env,USERS:1e6,RELAY_NODES:255,TRANSPORT:'quic'});
  assert.equal(huge.changes.length,4);
  assert.equal(stressPlan({nodes:2}).env.FANOUT,1);
  assert.equal(stressPlan({...b,transport:'x; echo test'}).env.TRANSPORT,'tcp');
  assert.equal(stressPlan({...b,nodes:10000}).env.USERS,10000);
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
  const c=normalize({...b,nodes:1e6,fanout:256,clients:999999,relays:80000});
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
