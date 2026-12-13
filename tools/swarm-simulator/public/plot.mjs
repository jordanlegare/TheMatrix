import {resources,normalize} from './model.mjs';
export const colors=['#ffb85c','#70abff','#b095ff','#49e4b2'];
export const fmt=(n,dp=2)=>Number.isFinite(n)?n.toLocaleString('en-US',{maximumFractionDigits:dp}):'No capacity';
export const short=n=>n>=1e9?fmt(n/1e9,1)+'B':n>=1e6?fmt(n/1e6,1)+'M':n>=10000?fmt(n/1e3,1)+'k':fmt(n,n>=100?1:2);
export const pct=n=>!Number.isFinite(n)?'No capacity':n>0&&n<.001?'<0.1%':short(n*100)+'%';
export function chartSetup(){
 const canvas=document.getElementById('chart'),ctx=canvas.getContext('2d');
 const range=document.getElementById('range'),tip=document.getElementById('charttip');
 let config,role,hi,lo,pinned=null,ts,scaleX,start,xmax,lines;
 function at(n){return resources(normalize({...config,nodes:n}),role).cards}
 function update(){
   hi=Number(range.value);lo=Math.min(hi-1,Math.max(2,config.fanout+1,config.clients+1,config.relays+1));
   ts=Array.from({length:141},(_,i)=>Math.round(lo+(hi-lo)*i/140));
   lines=ts.map(n=>at(n).map(d=>isFinite(d.ratio)?d.ratio:null));
   pinned=null;tip.hidden=true;
   draw();
 }
 function draw(){
   if(!config)return;
   const dpr=Math.min(devicePixelRatio||1,2),w=canvas.clientWidth,h=canvas.clientHeight;
   canvas.width=w*dpr;canvas.height=h*dpr;ctx.scale(dpr,dpr);
   const peak=Math.max(1.1,...lines.flat().filter(Number.isFinite));
   const p=10**Math.floor(Math.log10(peak*25)),step=Math.ceil(peak*25/p)*p/100;
   start=peak>9?68:48;xmax=w-24;
   const bottom=h-25,y=v=>bottom-(bottom-17)*v/(step*4);
   scaleX=n=>start+(xmax-start)*(n-lo)/(hi-lo);
   const line=(x1,y1,x2,y2,color,dash=[])=>{
     ctx.setLineDash(dash);ctx.strokeStyle=color;ctx.beginPath();ctx.moveTo(x1,y1);ctx.lineTo(x2,y2);ctx.stroke();
   };
   ctx.font='12px Inter, sans-serif';ctx.textAlign='right';ctx.fillStyle='#96a5ba';ctx.lineWidth=1;
   for(let i=0;i<=4;i++){
     const py=y(step*i);
     ctx.fillText(pct(step*i),start-10,py+4);
     line(start,py,xmax,py,'#29333e',[3,4]);
   }
   const ticks=w>540?5:3;
   ctx.textAlign='center';
   for(let i=0;i<=ticks;i++){
     const n=Math.round(lo+(hi-lo)*i/ticks);
     ctx.fillText(short(n),scaleX(n),h-3);
   }
   if(y(1)<bottom-15){
     line(start,y(1),xmax,y(1),'#c58f62',[6,5]);
     ctx.textAlign='right';ctx.fillStyle='#dda579';ctx.fillText('Budget',xmax,y(1)-6);
   }
   ctx.setLineDash([]);
   for(let j=0;j<4;j++){
     ctx.beginPath();ctx.lineWidth=2;ctx.strokeStyle=colors[j];
     lines.forEach((row,i)=>{if(row[j]!==null)ctx.lineTo(scaleX(ts[i]),y(row[j]))});ctx.stroke();
   }
   const n=pinned??config.nodes,x=scaleX(n),points=at(n);
   ctx.lineWidth=1.2;line(x,8,x,bottom,'#80909f',[3,3]);ctx.setLineDash([]);
   for(const [i,d] of points.entries()){
     if(!isFinite(d.ratio))continue;
     ctx.fillStyle=colors[i];ctx.beginPath();ctx.arc(x,y(d.ratio),4,0,Math.PI*2);ctx.fill();
   }
   if(pinned===null){
     ctx.fillStyle='#e4eaf3';ctx.textAlign=x>w-120?'right':'left';
     ctx.fillText(short(n)+' peers',x+(x>w-120?-6:6),12);
   }else{
     tip.hidden=false;
     tip.innerHTML='<strong>'+fmt(n)+' peers</strong>'+points.map((d,i)=>'<div class="minirow" style="color:'+colors[i]+'">'+d.name.replace(' saturation','')+' <span>'+pct(d.ratio)+'</span></div>').join('');
     tip.style.left=Math.max(0,x>w/2?x-tip.offsetWidth-8:Math.min(w-tip.offsetWidth,x+8))+'px';
     tip.style.top='8px';
   }
 }
 function hide(){pinned=null;tip.hidden=true;draw()}
 canvas.onpointermove=canvas.onpointerdown=e=>{
   pinned=Math.max(lo,Math.min(hi,Math.round(lo+(e.offsetX-start)/(xmax-start)*(hi-lo))));draw();
 };
 canvas.onpointerleave=canvas.onblur=hide;
 canvas.onkeydown=e=>{
   if(e.key==='Escape')hide();
   if(!['ArrowRight','ArrowLeft'].includes(e.key))return;
   e.preventDefault();
   pinned=Math.min(hi,Math.max(lo,(pinned??config.nodes)+(e.key==='ArrowLeft'?-1:1)*Math.max(1,Math.round((hi-lo)/100))));draw();
 };
 range.onchange=update;
 new ResizeObserver(draw).observe(canvas);
 return (c,r)=>{
   const old=config?.nodes!==c.nodes?'':range.value;config={...c};role=r;
   const opts=[100,1000,10000,60000,100000,1000000].filter(n=>n>=c.nodes);
   range.innerHTML=opts.map(n=>'<option value="'+n+'">Up to '+fmt(n)+' peers</option>').join('');
   range.value=old||String(opts.find(n=>n>=c.nodes*1.5)??opts.at(-1));
   const cards=at(c.nodes);
   document.getElementById('chartlegend').innerHTML=cards.map((v,i)=>'<span style="--c:'+colors[i]+'">'+v.name+(isFinite(v.ratio)?'':' (unavailable)')+'</span>').join('');
   update();
 };
}
