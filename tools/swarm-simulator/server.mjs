import {createServer} from 'node:http';
import os from 'node:os';
import {readFileSync,renameSync,writeFileSync,unlinkSync} from 'node:fs';
import {randomUUID} from 'node:crypto';
import {setTimeout as delay} from 'node:timers/promises';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {baseline,normalize} from './public/model.mjs';
import {sweep,sweepReport} from './public/sweep.mjs';
import {rolesText} from './public/stats.mjs';

const optional=file=>{try{return readFileSync(file,'utf8').trim()}catch{return ''}};
function cpuTicks(){
  const cpus=os.cpus();
  const total=cpus.reduce((a,cpu)=>a+Object.values(cpu.times).reduce((x,y)=>x+y,0),0);
  const idle=cpus.reduce((a,cpu)=>a+cpu.times.idle,0);
  const group=Number(optional('/sys/fs/cgroup/cpu.stat').match(/usage_usec\s+(\d+)/)?.[1]);
  return {total,idle,group,time:performance.now()};
}
export async function probe(){
  let cores=os.availableParallelism();
  const [quota,period]=optional('/sys/fs/cgroup/cpu.max').split(/\s+/).map(Number);
  if(quota>0&&period>0)cores=Math.min(cores,quota/period);
  const a=cpuTicks();await delay(400);const b=cpuTicks();
  const inGroup=Number.isFinite(b.group-a.group)&&quota>0&&period>0;
  const raw=inGroup?(b.group-a.group)/((b.time-a.time)*1000*cores):b.total>a.total?1-(b.idle-a.idle)/(b.total-a.total):0;
  const cpuLoad=+Math.max(0,Math.min(100,raw*100)).toFixed(2);
  let total=os.totalmem();
  let available=Number(optional('/proc/meminfo').match(/MemAvailable:\s+(\d+)/)?.[1])*1024||os.freemem();
  const cap=Number(optional('/sys/fs/cgroup/memory.max'));
  const used=Number(optional('/sys/fs/cgroup/memory.current'));
  if(cap>0&&cap<=total){total=cap;available=Math.min(available,Math.max(0,cap-used))}
  const fdLimit=Number(optional('/proc/self/limits').match(/Max open files\s+(\d+)/)?.[1])||null;
  const totalMiB=Math.floor(total/2**20);
  return {time:new Date().toISOString(),totalMiB,availableMiB:Math.min(totalMiB,Math.floor(available/2**20)),cores:+cores.toFixed(2),cpuLoad,fdLimit,cpuSampleMs:Math.round(b.time-a.time)};
}
function writeStats(file,text){
  const temp=new URL('.stats-'+randomUUID(),file);
  try{
    writeFileSync(temp,text,{flag:'wx',mode:0o600});
    renameSync(temp,file);
  }catch(error){try{unlinkSync(temp)}catch{}throw error}
}
const types={html:'text/html; charset=utf-8',css:'text/css',svg:'image/svg+xml',mjs:'text/javascript',woff:'font/woff',txt:'text/plain'};
export async function makeServer({file=new URL('./simulator.stats',import.meta.url),auto=true}={}){
  let state=null,snapshot=null,pending=null;
  const finish=(config,role)=>{
    const run=sweep(config,role),text=sweepReport(run,snapshot);
    writeStats(file,text);
    state={run,text,snapshot,saved:true};
    const unit=role==='all'?'modeled live workers':'modeled network peers';
    const reason=run.reasons.length?run.reasons.join(' + ')+' reached 80%':'model ceiling';
    console.log('DONE | '+run.last.peers+' '+unit+' | '+reason+' | '+fileURLToPath(file));
    return state;
  };
  const server=createServer(async(req,res)=>{
    const host=req.headers.host||'',port=req.socket.localPort;
    const loopback=['localhost','127.0.0.1'].some(h=>host===h+':'+port||(port===80&&host===h));
    const send=(status,type,content)=>{
      if(res.writableEnded)return;
      res.writeHead(status,{'Content-Type':type,'Cache-Control':'no-store','X-Content-Type-Options':'nosniff',
        'Cross-Origin-Resource-Policy':'same-origin','Content-Security-Policy':"default-src 'self'; style-src 'self' 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'; object-src 'none'"});
      res.end(content);
    };
    const fail=(code=400)=>send(code,'text/plain','Request declined');
    const json=v=>send(200,'application/json',JSON.stringify(v));
    if(!loopback)return fail(403);
    try{
      const path=req.url.split('?')[0];
      if(path.startsWith('/api/')){
        if(req.headers['x-simulator']!=='local'||(req.headers.origin&&req.headers.origin!=='http://'+host))return fail(403);
        if(req.method==='GET'&&path==='/api/state'){await pending;return json(state)}
        if(req.method==='GET'&&path==='/api/resources'){snapshot=await probe();return json(snapshot)}
        if(req.method==='POST'&&path==='/api/run'){
          let body='';
          for await(const part of req){body+=part;if(body.length>12000)return fail(413)}
          let request;try{request=JSON.parse(body)}catch{return fail()}
          if(!request?.input||typeof request.input!=='object'||typeof request.role!=='string'||!Object.hasOwn(rolesText,request.role))return fail();
          return json(finish(normalize(request.input),request.role));
        }
        return fail(404);
      }
      if(req.method!=='GET'&&req.method!=='HEAD')return fail(405);
      const name=path==='/'?'index.html':path.slice(1);
      if(!/^(fonts\/)?[a-zA-Z0-9_-]+\.(html|css|svg|mjs|woff|txt)$/.test(name))return fail(404);
      let content=readFileSync(new URL('./public/'+name,import.meta.url));
      if(name==='index.html')content=content.toString().replace('<html lang="en">','<html lang="en" data-local>');
      send(200,types[name.split('.').pop()],content);
    }catch(e){if(e.code!=='ENOENT')console.error(e.message);fail(e.code==='ENOENT'?404:500)}
  });
  server.startSweep=()=>pending=(async()=>{
    snapshot=await probe();
    return finish({...baseline,ram:snapshot.totalMiB/1024,usedMiB:snapshot.totalMiB-snapshot.availableMiB,
      cores:snapshot.cores,cpuLoad:snapshot.cpuLoad,fds:snapshot.fdLimit||baseline.fds,
      nodeRam:Math.max(1,snapshot.availableMiB),nodeFds:snapshot.fdLimit||baseline.nodeFds},'all');
  })().finally(()=>{pending=null});
  if(auto)await server.startSweep();
  return server;
}
function listen(server,port){
 return new Promise((resolve,reject)=>{
   const onError=e=>{server.off('listening',onReady);reject(e)};
   const onReady=()=>{server.off('error',onError);resolve()};
   server.once('error',onError);server.once('listening',onReady);server.listen(port,'127.0.0.1');
 });
}
if(process.argv[1]&&import.meta.url===pathToFileURL(process.argv[1]).href){
 const server=await makeServer({auto:false});
 const port=Number(process.env.PORT??80);
 try{await listen(server,port)}
 catch(e){
   if(port!==80||!['EACCES','EADDRINUSE'].includes(e.code))throw e;
   console.warn('Port 80 unavailable ('+e.code+'). Trying localhost:8080.');
   await listen(server,8080);
 }
 console.log('TheMatrix local simulator · http://localhost:'+server.address().port+'/');
 try{await server.startSweep()}catch(error){console.error('Could not save simulator.stats.',error.message)}
 console.log('Dashboard available. Use Ctrl+C to close the server.');
}
