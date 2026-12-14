// The Rust live-soak writer emits simple comma-delimited numeric fields and
// separate restart and completion rows. Keep imported evidence independent of projections.
export const maxSoakBytes = 16 * 1024 * 1024;
const metrics = {
  rss_mib:'Current RSS (MiB)', anonymous_rss_mib:'Anonymous RSS (MiB)',
  file_rss_mib:'File RSS (MiB)', rss_high_water_mib:'High-water RSS (MiB)',
  open_fds:'Open files', threads:'Threads', total_connections:'Connection endpoints',
  local_seed_records:'Local seeds', active_downloads:'Active downloads',
  pending_file_requests:'Pending file requests', pending_seed_inventory_requests:'Pending inventory',
  pending_relay_directory_requests:'Pending directory', completed_transfer_receipts:'Receipts',
  transfer_status_rows:'Status rows', relay_server_reservations:'Relay reservations',
  directory_oldest_secs:'Oldest directory (s)',directory_overdue:'Directory ≥60 s',
  directory_overdue_untracked:'Overdue off wire',inventory_outstanding:'Open inventory streams',
  seed_jobs:'Active seed jobs',finalizing_downloads:'Finalizing downloads',retry_entries:'Download retries',
  cycles_completed:'Completed cycles',rust_live_bytes:'Live Rust heap (MiB)',rust_peak_bytes:'Peak Rust heap (MiB)'
};

export function analyzeSoak(text){
  if(text.length>maxSoakBytes)throw Error('Choose one live-soak.csv up to 16 MiB.');
  const lines=text.trim().split(/\r?\n/);
  if(lines.length>65000)throw Error('Use up to 65,000 rows from one run.');
  const header=lines.shift().split(',');
  const cols=new Map(header.map((name,i)=>[name,i]));
  if(cols.size!==header.length||!['sample','elapsed_secs','event','node_count','rss_mib'].every(k=>cols.has(k))){
    throw Error('Expected a live-soak.csv header. Choose the process log for one transport.');
  }
  const rows=[];
  let restarts=0,complete=false,profile=null;
  for(const line of lines){
    if(!line.trim())continue;
    const cells=line.split(',');
    const event=cells[cols.get('event')];
    if(complete)throw Error('Unexpected data after completion. Choose one run at a time.');
    if(cells.length!==header.length)throw Error('Unexpected or truncated soak row.');
    const number=key=>{
      const value=cells[cols.get(key)]?.trim();
      if(!value)return null;
      const n=Number(value);
      if(!Number.isFinite(n)||n<0)throw Error('Invalid '+key+' value.');
      return n;
    };
    const row={id:number('sample'),seconds:number('elapsed_secs'),nodes:number('node_count'),relays:number('relay_role_nodes')};
    if(event==='restart'||event==='complete'){
      const prev=rows.at(-1);
      if(!prev||row.id!==prev.id||row.seconds===null||row.seconds<prev.seconds||
          row.nodes!==prev.nodes||row.relays!==prev.relays)throw Error('Inconsistent soak event row.');
      if(event==='restart')restarts++;
      else complete=true;
      continue;
    }
    if(event!=='sample')throw Error('Unexpected soak event.');
    for(const key of Object.keys(metrics)){
      const n=number(key);
      row[key]=n!==null&&key.endsWith('_bytes')?n/2**20:n;
    }
    if(cols.has('cycles_completed')){
      const current={runner:cells[cols.get('runner')],transport:cells[cols.get('transport')],
        scheduled:number('cycles_scheduled'),cap:number('cycle_cap'),interval:number('activity_interval_secs'),
        clients:number('transfer_clients'),file:number('file_mib')};
      if(!['stress-core','swarm-stress'].includes(current.runner)||!['tcp','quic'].includes(current.transport)||
          ![current.scheduled,current.cap,current.interval,current.clients,current.file,row.cycles_completed].every(Number.isSafeInteger)||
          current.scheduled>current.cap||row.cycles_completed>current.scheduled||
          row.cycles_completed<(rows.at(-1)?.cycles_completed??0)||
          (profile&&Object.keys(profile).some(k=>current[k]!==profile[k])))throw Error('Inconsistent cycle or workload data.');
      profile=current;
    }
    if(row.rss_mib===null||row.seconds===null||!Number.isInteger(row.id)||row.id<1||
        !Number.isInteger(row.nodes)||row.nodes<2)throw Error('Missing sample, time, node count or current RSS.');
    const prev=rows.at(-1);
    if(prev&&(row.id<=prev.id||row.seconds<prev.seconds||row.nodes!==prev.nodes||row.relays!==prev.relays)){
      throw Error('Choose one transport and one run, with samples in order.');
    }
    rows.push(row);
  }
  if(!rows.length)throw Error('No RSS samples were found.');
  const first=rows[0],last=rows.at(-1);
  const base=rows.find(r=>r.id===5);
  const summary={};
  for(const [key,name] of Object.entries(metrics)){
    let max=null;
    for(const r of rows)if(r[key]!==null)max=Math.max(max??0,r[key]);
    if(max===null)continue;
    const baseline=base?.[key]??null;
    const growth=(baseline===null||last[key]===null)?null:last[key]-baseline;
    summary[key]={name,first:first[key],last:last[key],max,baseline,growth};
  }
  // Use minima in equal sample-count windows to make transient peaks easier
  // to distinguish from a rising floor. Never classify heap ownership by RSS.
  const settled=rows.filter(r=>r.id>=5);
  const windows=base&&settled.length>=16?Array.from({length:4},(_,i)=>
    settled.slice(Math.floor(i*settled.length/4),Math.floor((i+1)*settled.length/4))):null;
  const floors=key=>windows?.map(w=>w.every(r=>r[key]!==null)?
    w.reduce((min,r)=>Math.min(min,r[key]),Infinity):null)??null;
  // Receipts in legacy logs are only a proxy. They can stop changing
  // when no new items are admitted or the bounded journal fills.
  const activity=profile?'cycles_completed':'completed_transfer_receipts';
  let changed=null;
  for(let i=1;i<rows.length;i++){
    if(rows[i-1][activity]!==null&&rows[i][activity]>rows[i-1][activity])changed=rows[i];
  }
  const tail=changed?{seconds:last.seconds-changed.seconds,rss:last.rss_mib-changed.rss_mib}:null;
  return {profile,tail,samples:rows.length,elapsed:last.seconds-first.seconds,nodes:first.nodes,
    relays:first.relays,restarts,complete,metrics:summary,floors:floors('rss_mib'),
    heapFloors:floors('rust_live_bytes'),anonFloors:floors('anonymous_rss_mib'),ratio:first.rss_mib?last.rss_mib/first.rss_mib:null};
}

export function formatSoak(s){
  const f=v=>v===null?'—':String(Number(v.toFixed(2)));
  const rss=s.metrics.rss_mib;
  const lines=[
    'Measured process samples · '+s.nodes+' live nodes'+(s.relays===null?'':' · '+s.relays+' relays'),
    s.samples+' samples spanning '+f(s.elapsed/60)+' min · '+s.restarts+' recorded restarts',
    s.complete?'Completion row present':'No completion row in this file',
    'Current RSS '+f(rss.first)+' to '+f(rss.last)+' MiB'+(s.ratio===null?'':' ('+s.ratio.toFixed(2)+'×)'),
    'Growth since sample 5 · '+(rss.growth===null?'baseline unavailable':f(rss.growth)+' MiB')
  ];
  if(s.profile){
    const p=s.profile,n=s.metrics.cycles_completed.last;
    lines.push(p.runner+' · '+p.transport.toUpperCase()+' · '+p.clients+' clients × '+p.file+' MiB',
      n+'/'+p.scheduled+' scheduled cycles · cap '+p.cap+' · interval '+p.interval+' s');
    if(s.complete&&n!==p.scheduled)lines.push('Warning · Cycle count does not match the schedule.');
  }else lines.push('Legacy log · Schedule unknown. Receipts alone cannot prove cycle completion.');
  if(s.tail)lines.push(f(s.tail.seconds/60)+' min since last '+(s.profile?'cycle':'receipt increase')+
    ' · RSS change '+f(s.tail.rss)+' MiB');
  if(s.floors){
    lines.push('Four consecutive windows from sample 5, grouped by sample count',
      'Lowest RSS in MiB · '+s.floors.map(f).join(' / '),
      'Lowest anonymous RSS in MiB · '+s.anonFloors.map(f).join(' / '));
    if(s.metrics.rust_live_bytes)lines.push('Lowest live Rust heap in MiB · '+s.heapFloors.map(f).join(' / '));
  }else lines.push('Need sample 5 and at least 16 samples from there to compare four windows.');
  lines.push('','Metric'.padEnd(25)+'First'.padStart(10)+'Base #5'.padStart(11)+'Max'.padStart(11)+'Last'.padStart(11));
  for(const m of Object.values(s.metrics)){
    lines.push(m.name.padEnd(25)+[m.first,m.baseline,m.max,m.last].map((v,i)=>f(v).padStart(i?11:10)).join(''));
  }
  if(s.metrics.directory_overdue?.max>0)lines.push('Review directory requests aged 60 s or more in live-workers.csv.');
  if(s.metrics.rust_live_bytes)lines.push('Live Rust bytes exclude native libraries, allocator slack and thread stacks.');
  lines.push('','RSS alone cannot confirm or exclude a leak. Compare equal workloads.',
    'A rising anonymous floor warrants a heap profile. A flat floor after',
    'warm-up is consistent with reuse. Peaks alone do not show retention.');
  return lines.join('\n');
}
