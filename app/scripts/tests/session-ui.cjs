// Characterization before lifecycle fixes. Keep original outcomes in the step 00 tag.
// Node 24. Use the actual UI source and deterministic mocked Tauri/DOM.
const fs=require('node:fs'), vm=require('node:vm'), assert=require('node:assert/strict');
const src = name => fs.readFileSync(require('node:path').join(__dirname, '../../ui', name + '.js'), 'utf8');
const handlers={}, lines={addEventListener(){},scrollHeight:10,clientHeight:10,scrollTop:0};
const base=()=>({document:{getElementById:()=>lines,querySelectorAll:()=>[],querySelector:()=>null,addEventListener(){},body:{classList:{toggle(){}}}},window:{addEventListener(){},__TAURI__:{core:{invoke:()=>new Promise(()=>{})},dialog:{},event:{listen:(n,f)=>handlers[n]=f}}},overlayConfig:()=>({lines:4,linger:20}),setInterval(){},Date:{now:()=>1000}});
const overlay=vm.createContext(base());
const run=(ctx,s)=>vm.runInContext(s,ctx);
run(overlay,src('overlay'));
const send=(id,stage,translation)=>handlers.caption({payload:{id,stage,translation}});
send(0,'final','OLD_0_LONG');send(1,'final','OLD_1');
send(0,'streaming','NEW');
let observed=run(overlay,'readable().map(x=>x.translation).join(",")');
console.log('J1 restart without hidden/reset, new 0 streaming:',observed);
assert.equal(observed,'OLD_0_LONG,OLD_1');
send(0,'final','NEW');
console.log('J2 new 0 final:',run(overlay,'readable().map(x=>x.translation).join(",")'));
assert.equal(run(overlay,'readable().length'),2);
handlers['overlay-hidden']({});
assert.equal(run(overlay,'caps.size'),0);
send(0,'final','NEW');send(0,'partial','LATE');
assert.equal(run(overlay,'caps.get(0).translation'),'LATE');
console.log('J3 injected late partial after final:',run(overlay,'caps.get(0).translation'));
async function main(){
 const waiting=[];
 const env=base();env.window.__TAURI__.core.invoke=(cmd)=>new Promise(r=>{if(cmd==='history')waiting.push(r)});
 const app=vm.createContext(env);run(app,src('app'));
 const old=run(app,'loadHistory()'), fresh=run(app,'loadHistory()');
 waiting[1]([{source:'NEW'}]);await fresh;waiting[0]([{source:'OLD'}]);await old;
 console.log('J4 history response order 2 then 1:',run(app,'hist[0].source'));assert.equal(run(app,'hist[0].source'),'OLD');

 const shell={innerHTML:''};
 env.document.documentElement={};env.document.querySelector=sel=>sel==='#app'?shell:sel==='#page'?{dataset:{},querySelectorAll:()=>[]}:null;
 env.I18N={en:{stop:"STOP",start:"START"}};
 run(app,'PAGES.models=()=>"";page="models";snap={running:true,terms_accepted:true,settings:{selection:{asr:"a",vad:"v",translator:"t"}},downloaded:["a","v","t"]};render()');
 const disabled=()=>/data-act="toggle"[^>]*disabled/.test(shell.innerHTML);
 assert(shell.innerHTML.includes('STOP')&&!disabled());
 run(app,'snap.settings.selection.asr="missing";render()');
 console.log('J6 running=true, changed selection to missing, stop disabled:',disabled());
 assert(!disabled()&&shell.innerHTML.includes("STOP"));
 run(app,'snap.phase="stopping";render()');
 assert(disabled());
 run(app,'snap.running=false;snap.phase="idle";render()');
 assert(disabled()&&shell.innerHTML.includes("START"));
}
main().catch(e=>{console.error(e);process.exitCode=1});
