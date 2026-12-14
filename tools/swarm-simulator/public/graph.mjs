import {neighbors,roles,isRelay} from './model.mjs';
import {icon} from './icons.mjs';
const $=id=>document.getElementById(id);
const num=n=>n.toLocaleString('en-US');
const tau=Math.PI*2;
// A deterministic 3D layout. The ring determines which points are linked, never distance on screen.
function positions(n){
  let seed=235273;
  const rnd=()=>((seed=(Math.imul(1664525,seed)+1013904223)>>>0)/2**32);
  const points=[];
  for(let i=0;i<n;i++){
    const y=(i+.5)/n*2-1,theta=i*2.399963+rnd()*.24;
    const r=Math.sqrt(1-y*y),size=.84+.2*rnd()-(rnd()<.21?.33*rnd():0);
    points.push([r*Math.cos(theta)*size,y*size,r*Math.sin(theta)*size]);
  }
  const ordered=[];
  let current=points.splice(Math.floor(n*.39),1)[0];
  ordered.push(current);
  while(points.length){
    let best=Infinity,idx=0;
    for(let i=0;i<points.length;i++){
      const p=points[i],d=(p[0]-current[0])**2+(p[1]-current[1])**2+(p[2]-current[2])**2;
      if(d<best){idx=i;best=d}
    }
    current=points.splice(idx,1)[0];ordered.push(current);
  }
  // Redistribute short runs to keep distant spans visible between local neighborhoods.
  const chunks=[];
  while(ordered.length)chunks.push(ordered.splice(0,11));
  for(let i=chunks.length-1;i>0;i--){
    const k=Math.floor(rnd()*(i+1));[chunks[i],chunks[k]]=[chunks[k],chunks[i]];
  }
  const layout=chunks.flat();
  // Spread the seed, second relay and early clients around the map.
  if(n>24)for(let i=0;i<9;i++){
    const j=9+Math.floor((n-9)*(i+.35)/9);
    [layout[i],layout[j]]=[layout[j],layout[i]];
  }
  return layout;
}
export function setupGraph(){
  const canvas=$('space'),box=$('topology'),ctx=canvas.getContext('2d'),info=$('peerinfo'),tip=$('hover');
  let c, selected=null,hovered=null, pts=[],edges=[],coords=[],labels=[],zoom=1,rx=.2,ry=-.3,w=0,h=0,drag=null;
  const max=600;
  function rebuild(){
    const n=c.nodes;
    const chosen=new Set();
    if(n>max){
      chosen.add(0);
      if(selected!==null){
        chosen.add(selected);
        for(const id of neighbors(c,selected))chosen.add(id);
      }
      for(let j=0;j<30&&chosen.size<max;j++){
        for(let k=0;k<20&&chosen.size<max;k++)chosen.add(Math.floor(j*n/30)+k);
      }
      for(let k=0;chosen.size<max;k++)chosen.add(k);
    } else for(let k=0;k<n;k++)chosen.add(k);
    labels=[...chosen].sort((a,b)=>a-b);
    if(coords.length!==labels.length)coords=positions(labels.length);
    const lookup=new Map(labels.map((id,i)=>[id,i]));
    edges=[];
    const d=Math.min(c.fanout,Math.floor(n/2));
    for(let j=0;j<d;j++){
      for(let i=0;i<labels.length;i++){
        const id=labels[i],target=(id+j+1)%n;
        const t=lookup.get(target);
        if(t!==undefined&&(j+1!==n/2||target>id))edges.push([i,t]);
        if(edges.length>=6000)break;
      }
      if(edges.length>=6000)break;
    }
    const sample=$('sampled');
    sample.hidden=c.nodes<=max&&edges.length>=c.nodes*Math.min(c.nodes-1,c.fanout*2)/2;
    sample.textContent=(n>max?num(labels.length)+' of '+num(n)+' peers':'Links')+' sampled';
    render();
  }
  function resize(){
    const scale=Math.min(devicePixelRatio||1,2);
    w=canvas.clientWidth;h=canvas.clientHeight;
    canvas.width=Math.round(w*scale);canvas.height=Math.round(h*scale);
    ctx.setTransform(scale,0,0,scale,0,0);if(c)render();
  }
  function render(){
    if(!c||!w)return;
    const sx=Math.sin(rx),cx=Math.cos(rx),sy=Math.sin(ry),cy=Math.cos(ry);
    const small=w<590;
    const centerX=w*(small?.5:.558),centerY=h*(small?.591:.514);
    const width=Math.min(w*(small?.456:.363),h*.9)*zoom;
    const height=Math.min(h*(small?.302:.413),width*.83)*zoom;
    const focus=hovered??selected;
    const adjacent=new Set(focus===null?[]:neighbors(c,focus));
    ctx.clearRect(0,0,w,h);
    pts=coords.map(([x,y,z],i)=>{
      const a=x*cy+z*sy,b=z*cy-x*sy,f=b*cx+y*sx;
      const px=a*width*(1+f*.09),py=(y*cx-b*sx)*height*(1+f*.09);
      return {x:centerX+px+py*.08,y:centerY+py-px*.063,z:f,id:labels[i]};
    });
    const hot=pts.find(p=>p.id===focus);
    if(hot&&selected!==null&&hovered===null){
      const shiftX=Math.max(0,(small?52:124)-hot.x)+Math.min(0,w-(small?52:270)-hot.x);
      const shiftY=Math.max(0,80-hot.y)+Math.min(0,h-60-hot.y);
      for(const p of pts){p.x+=shiftX;p.y+=shiftY}
    }
    const path=(p,q)=>{ctx.moveTo(p.x,p.y);ctx.lineTo(q.x,q.y)};
    const groups=Array.from({length:9},()=>new Path2D());
    for(const [a,b] of edges){
      const p=pts[a],q=pts[b];
      const dist=Math.hypot(p.x-q.x,p.y-q.y)/width;
      const shade=Math.max(0,Math.min(8,Math.round(4.1+(p.z+q.z)*1.8-dist*2.7)));
      groups[shade].moveTo(p.x,p.y);groups[shade].lineTo(q.x,q.y);
    }
    for(let i=0;i<groups.length;i++){
      ctx.lineWidth=.63+i*.043;
      ctx.strokeStyle=i<3?'#329a91':'#4de5bb';
      ctx.globalAlpha=(.092+i*.039)*(hot?.24:1)*(edges.length>3500?.69:1);
      ctx.stroke(groups[i]);
    }
    if(hot){
      ctx.beginPath();
      for(const q of pts)if(adjacent.has(q.id))path(hot,q);
      ctx.lineWidth=1.5;ctx.strokeStyle='#6bfac6';ctx.globalAlpha=.87;ctx.stroke();
    }
    const sizeFactor=(small?.84:1)*Math.min(1.45,Math.sqrt(zoom))*(pts.length>400?.82:1);
    for(const p of [...pts].sort((a,b)=>a.z-b.z)){
      const relay=isRelay(c,p.id),client=p.id>0&&p.id<=c.clients;
      const active=p.id===focus||adjacent.has(p.id);
      const color=relay?'#ffbd52':client?'#61b2ff':p.z<-.25?'#36c3a1':'#54f8c2';
      ctx.globalAlpha=hot&&!active?.23:active||relay||client?1:.8+.2*p.z;
      const s=(relay?5.5:client?4.7:2.82+1.05*p.z)*sizeFactor*(active?1.27:1);
      const grad=ctx.createRadialGradient(p.x,p.y,s*.32,p.x,p.y,s*4.4);
      grad.addColorStop(0,color+'95');grad.addColorStop(.34,color+'37');grad.addColorStop(1,color+'00');
      ctx.fillStyle=grad;ctx.fillRect(p.x-s*4.5,p.y-s*4.5,s*9,s*9);
      ctx.beginPath();ctx.fillStyle=color;
      if(relay){
        const t=s*1.19;ctx.moveTo(p.x-t,p.y);ctx.lineTo(p.x,p.y-t);ctx.lineTo(p.x+t,p.y);ctx.lineTo(p.x,p.y+t);ctx.closePath();
      }else ctx.arc(p.x,p.y,s,0,tau);
      ctx.fill();
      if(client||relay||p.z>.33){
        ctx.beginPath();ctx.arc(p.x,p.y,s*.55,0,tau);ctx.fillStyle=client&&relay?'#65b2ff':'#eefffaad';ctx.fill();
      }
      if(p===hot){
        ctx.beginPath();ctx.arc(p.x,p.y,s+6,0,tau);ctx.strokeStyle='#fff';ctx.lineWidth=1.6;ctx.stroke();
      }
    }
    ctx.globalAlpha=1;
    $('out').disabled=zoom<=.55;$('in').disabled=zoom>=3;
  }
  function inspect(id){
    selected=id;hovered=null;tip.hidden=true;$('finder').hidden=true;
    info.hidden=id===null;
    if(id!==null){
      const near=neighbors(c,id);
      info.innerHTML='<div class="row"><strong>Peer #'+id+'</strong><button class="x" aria-label="Clear selection">'+icon('close',16)+'</button></div><p>'+roles(c,id).join(' · ')+'</p><div class="subtle">'+near.length+' neighbors · '+c.transport.toUpperCase()+'</div><div class="linkrow">'+near.map(n=>'<button data-peer="'+n+'">#'+n+'</button>').join('')+'</div>';
    }
    if(c.nodes>max)rebuild();else render();
  }
  info.onclick=e=>{
    const btn=e.target.closest('button');if(btn)inspect(btn.dataset.peer===undefined?null:+btn.dataset.peer);
  };
  function pick(e){
    const rect=canvas.getBoundingClientRect();
    let maxDist=e.pointerType==='touch'?20:11,id=null;
    for(const p of pts){
      const d=Math.hypot(e.clientX-rect.x-p.x,e.clientY-rect.y-p.y);
      if(d<maxDist){id=p.id;maxDist=d}
    }
    return id;
  }
  function unhover(){
    tip.hidden=true;
    if(hovered!==null){hovered=null;render()}
    canvas.style.cursor='';
  }
  canvas.onpointerdown=e=>{
    if(!e.isPrimary)return;
    drag={x:e.clientX,y:e.clientY,rx,ry,moved:false,id:pick(e)};
    canvas.setPointerCapture(e.pointerId);unhover();
  };
  canvas.onpointermove=e=>{
    if(!e.isPrimary)return;
    if(drag){
      const dx=e.clientX-drag.x,dy=e.clientY-drag.y;
      if(Math.hypot(dx,dy)>4)drag.moved=true;
      if(drag.moved){rx=drag.rx-dy*.009;ry=drag.ry+dx*.009;render()}
      return;
    }
    const target=pick(e);
    if(target===null){unhover();return}
    canvas.style.cursor='pointer';
    if(selected===null&&hovered!==target){hovered=target;render()}
    tip.hidden=false;
    tip.textContent='Peer #'+target+' · '+roles(c,target).join(' + ');
    tip.style.left=Math.max(5,Math.min(w-tip.offsetWidth-7,e.offsetX+14))+'px';
    tip.style.top=Math.max(2,e.offsetY-43)+'px';
  };
  canvas.onpointerleave=unhover;
  canvas.onpointerup=e=>{
    if(drag&&!drag.moved&&e.isPrimary)inspect(drag.id===selected?null:drag.id);
    drag=null;
  };
  canvas.onpointercancel=()=>{drag=null;unhover()};
  function scale(by){zoom=Math.min(3,Math.max(.55,zoom*by));render()}
  $('in').onclick=()=>scale(1.2);$('out').onclick=()=>scale(1/1.2);
  $('fit').onclick=()=>{rx=.2;ry=-.3;zoom=1;inspect(null)};
  $('expand').onclick=()=>{
    const full=box.classList.toggle('full'),label=full?'Collapse graph':'Expand graph';
    $('expand').innerHTML=icon(full?'close':'expand');$('expand').title=label;
    $('expand').setAttribute('aria-label',label);resize();
  };
  $('find').onclick=()=>{
    const form=$('finder'),wasHidden=form.hidden;
    inspect(null);form.hidden=!wasHidden;
    if(wasHidden){$('peerNumber').value='';$('peerNumber').focus()}
  };
  $('finder').onsubmit=e=>{e.preventDefault();inspect(+$('peerNumber').value)};
  document.addEventListener('keydown',e=>{
    if(e.key==='Escape'&&!$('modal').open){
      if(selected!==null||!$('finder').hidden)inspect(null);
      else if(box.classList.contains('full'))$('expand').click();
    }
  });
  canvas.onkeydown=e=>{
    switch(e.key){
      case 'Enter':inspect(selected===null?0:null);break;
      case '+':case '=':scale(1.2);break;case '-':scale(1/1.2);break;
      case 'ArrowLeft':ry-=.15;break;case 'ArrowRight':ry+=.15;break;
      case 'ArrowUp':rx+=.15;break;case 'ArrowDown':rx-=.15;break;
      default:return;
    }
    e.preventDefault();render();
  };
  new ResizeObserver(resize).observe(canvas);
  return config=>{
    const rebuildNeeded=!c||c.nodes!==config.nodes||c.fanout!==config.fanout;
    const roleChanged=!c||c.runner!==config.runner||c.relays!==config.relays||c.clients!==config.clients||c.transport!==config.transport;
    c={...config};
    $('peerNumber').max=c.nodes-1;$('findlabel').textContent='Peer ID (0–'+num(c.nodes-1)+')';
    if(rebuildNeeded){selected=null;hovered=null;info.hidden=true;tip.hidden=true;rebuild()}
    else if(roleChanged){inspect(selected)}
  };
}
