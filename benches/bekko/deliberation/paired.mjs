import { readFileSync as read } from "node:fs";
import { resolve } from "node:path";
const total = (a,f) => a.reduce((s,q,i)=>s+Number(f(q,i)),0);

export function paired(a,b,key){
  const delta=a.map((q,i)=>q[key]-b[i][key]);
  let seed=27;
  const means=Array.from({length:10000},()=>{
    let n=0;
    for(let i=0;i<delta.length;i++){
      seed^=seed<<13;seed^=seed>>>17;seed^=seed<<5;
      n+=delta[Math.floor((seed>>>0)/2**32*delta.length)];
    }
    return n/(delta.length/100);
  }).sort((x,y)=>x-y);
  const ids = d => a.filter((q,i)=>Math.sign(delta[i])===d).map(q=>q.id);
  return {change:total(delta,x=>x)/(delta.length/100),interval:[means[249],means[9749]],better:ids(1),worse:ids(-1)};
}

export function resources(trial,name,times) {
  const entry=times.find(t=>t.arm===name);
  if(entry)return entry;
  const profile=read(resolve(trial,name+".log"),"utf8");
  const gnu=profile.match(/^([\d.]+) ([\d.]+) ([\d.]+) (\d+)$/m);
  if(gnu){
    const [,seconds,user,system,kib]=gnu.map(Number);
    return {seconds,user,system,rss:kib*1024};
  }
  const [,seconds,user,system]=profile.match(/([\d.]+) real\s+([\d.]+) user\s+([\d.]+) sys/).map(Number);
  const [,rss]=profile.match(/(\d+)\s+maximum resident set size/).map(Number);
  return {seconds,user,system,rss};
}
