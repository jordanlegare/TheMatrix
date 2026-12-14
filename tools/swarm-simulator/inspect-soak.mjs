import {readFileSync,statSync} from 'node:fs';
import {analyzeSoak,formatSoak,maxSoakBytes} from './public/soak.mjs';

const paths=process.argv.slice(2);
if(!paths.length){
  console.error('Usage: node tools/swarm-simulator/inspect-soak.mjs <live-soak.csv> [...]');
  process.exitCode=2;
}
for(const path of paths){
  try{
    const info=statSync(path);
    if(!info.isFile()||info.size>maxSoakBytes)throw Error('Expected a regular live-soak.csv up to 16 MiB.');
    console.log(path+'\n'+formatSoak(analyzeSoak(readFileSync(path,'utf8')))+'\n');
  }catch(e){
    console.error(path+' — '+e.message);
    process.exitCode=1;
  }
}
