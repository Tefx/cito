// purpose: verify the real Pi extension with the structural public host API and no npm packages.
// usage: node --test pi-bridge.mjs (also invoked by Rust cleanroom tests).
// effects: temporary Unix sockets and loopback HTTP only; all resources close in finally.
// requires: Node.js with type stripping and python3.
import assert from 'node:assert/strict';
import fs from 'node:fs';
import test from 'node:test';
import {syncBuiltinESMExports} from 'node:module';
import {createConnection, createServer as createSocketServer} from 'node:net';
import {createServer} from 'node:http';
import {appendFileSync, mkdirSync, writeFileSync, existsSync, statSync, unlinkSync} from 'node:fs';
import {execFile, execFileSync} from 'node:child_process';
import {promisify} from 'node:util';
import {join} from 'node:path';
import {fileURLToPath} from 'node:url';
import bridge from '../../../../plugins/pi/cito-bridge.ts';
test('Pi bridge rendering, socket repair, and shutdown', async t => {
const [pluginBin, daemonStatusPath] = process.argv.slice(2);
// Keep the nested fixture short enough for Darwin's 104-byte sun_path under TMPDIR.
const root=fs.mkdtempSync(join(process.env.TMPDIR || '/tmp','p'));
t.after(()=>fs.rmSync(root,{recursive:true,force:true}));
const state=join(root,'s'), path=join(state,'sockets',`pi-pid-${process.pid}.sock`);
const sentinel=join(state,'pi','endpoints',`pi-pid-${process.pid}.watch`);
process.env.HOME=root;
process.env.CITO_STATE_DIR=state;
process.env.CITO_PI_HOME=join(root,'.pi','agent');
process.env.CITO_CONFIG_PATH=join(state,'config.json');
process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='1';
const sessionKey = Symbol.for('cito.pi.sessionState');
function hostState() {
 const globals = Object.getOwnPropertyDescriptors(globalThis);
 // The one documented reload handoff is intentionally process-global.
 delete globals[sessionKey];
 return {globals, env:{...process.env}, cwd:process.cwd(), argv:[...process.argv]};
}
function assertHostUnchanged(before, phase) {
 const {globals, ...state} = hostState();
 const {globals: previous, ...expected} = before;
 assert.deepEqual(state,expected,`${phase}: host process state`);
 assert.deepEqual(Reflect.ownKeys(globals),Reflect.ownKeys(previous),`${phase}: global keys`);
 for (const key of Reflect.ownKeys(previous)) {
  assert.deepEqual(globals[key],previous[key],`${phase}: global ${String(key)}`);
 }
}
const handlers=new Map(), messages=[], badges=[], notices=[], registrations=[], calls=[];
let session='session-a', renderer, toolRenderer, command, attempts=0, failSend=false, stallHttp=false, holdHttp=false, heldArrival;
const held=[];
const firstPrompt={type:'message',message:{role:'user',content:[
 {type:'image',text:'Not a prompt'},
 {type:'text',text:'<skill name="review">\nReference text'},
 {type:'text',text:'</skill>\r\n<skill>Another reference</skill>\n\u0007\n  Review\t routing '+'🦀'.repeat(64)+'é🦀\nLater line'},
]}};
const branch=[{type:'message',message:{role:'assistant',content:'Not the user prompt'}},firstPrompt];
const about='Review routing '+'🦀'.repeat(64)+'é';
const entries=new Map(), steering=[];
let streaming=false, nextEntry=0;
const transcript=()=>join(root,`${session}.jsonl`);
const context={cwd:'/repo',isIdle:()=>!streaming,sessionManager:{getSessionId:()=>session,getSessionName:()=> 'Work',getSessionFile:transcript,getBranch:()=>branch,getEntries:()=>[...branch,...entries.get(session)??[]]},ui:{setStatus:(k,v)=>{assert.equal(k,'cito');badges.push(v);},notify:(s,t)=>notices.push({s,t})}};
function append(message, write=true) {
 const entry={type:'custom_message',id:`entry-${++nextEntry}`,...message};
 if(!entries.has(session))entries.set(session,[]);
 entries.get(session).push(entry);
 if(write) appendFileSync(transcript(),JSON.stringify(entry)+'\n');
 return entry;
}
const api={on:(n,f)=>handlers.set(n,f),registerMcpServer:(name,config)=>{if(++attempts===1)throw Error('Registry not ready');registrations.push({name,config});},registerMessageRenderer:(_n,r)=>{renderer=r},registerToolRenderer:r=>{toolRenderer=r},registerCommand:(_n,c)=>{command=c},sendMessage:(m,o)=>{if(failSend)throw Error('Retry');messages.push({m,o});if(streaming)steering.push(m);else append(m);}};
function request(value,fragment=false){return new Promise((resolve,reject)=>{const s=createConnection(path);let data='';s.setTimeout(2000,()=>s.destroy(Error('Timeout')));s.on('error',reject);s.on('close',()=>reject(Error('Socket closed before receipt')));s.on('connect',()=>{const raw=JSON.stringify(value)+'\n';if(fragment){s.write(raw.slice(0,5));s.end(raw.slice(5));}else s.write(raw);});s.on('data',c=>{data+=c;if(data.includes('\n')){s.destroy();resolve(JSON.parse(data));}});});}
async function waitForSocket() {
 const deadline=Date.now()+2000;
 for(;;) {
  try {assert.deepEqual(await request({op:'ping'}),{ok:true});return;}
  catch(error) {
   if(!['ENOENT','ECONNREFUSED'].includes(error.code)||Date.now()>=deadline)throw error;
   await new Promise(r=>setTimeout(r,10));
  }
 }
}
const legacyAddress='alice-very-long-project-abcdefgh1234';
const statusReceipt=registered=>({ok:true,registered,hubs:[{name:'personal',is_default:false},{name:'work',is_default:true}]});
const rpcReply=payload=>JSON.stringify({jsonrpc:'2.0',id:1,result:{content:[{type:'text',text:JSON.stringify(payload)}]}});
let defaultRegistered=false, commandWarnings=false, removed=1;
const secretPath=join(state,'daemon.secret');
let expectedSecret='a9'.repeat(32), httpRequests=0;
const server=createServer(async(req,res)=>{
 httpRequests++;
 let body='';for await(const chunk of req)body+=chunk;
 if(req.method!=='POST'||req.url!=='/mcp'||req.headers['x-cito-daemon-secret']!==expectedSecret) {
  res.writeHead(401,{'content-type':'application/json'}).end(JSON.stringify({error:'Daemon authentication required'}));
  return;
 }
 const call=JSON.parse(body);calls.push(call);
 if(holdHttp){held.push(res);heldArrival?.();return;}
 if(stallHttp)return;
 const {name,arguments:args}=call.params;
 const receipt = name==='cito_status' ? statusReceipt(defaultRegistered) : name==='cito_unlisten' ? {ok:true,removed} : {
  ok:true,listener_id:legacyAddress,scope:args.scope??'workspace',
  display_address:args.about==='Review'?'work:alice/pi#review':undefined,
  trust:args.about==='Review'?'untrusted':undefined,
 };
 if(commandWarnings) {
  if(name==='cito_status') receipt.warnings = [{hub:'personal',message:'Hub unavailable'}];
  else Object.assign(receipt,{warnings:['Some changes need attention'],maintenance_warning:'Session history unavailable'});
 }
 res.end(rpcReply(receipt));
});
const originalWatch=fs.watch;
let muteDirectory=false;
const watchPaths=new Set();
fs.watch=(file,options,callback)=>{
 watchPaths.add(file);
 assert.equal(options.persistent,false);
 return originalWatch(file,options,(...args)=>{
  if(file!==join(state,'sockets')||!muteDirectory)callback(...args);
 });
};
syncBuiltinESMExports();
t.after(()=>{fs.watch=originalWatch;syncBuiltinESMExports();});
try {
 mkdirSync(join(state,'sockets'),{recursive:true});execFileSync('python3',['-c','import socket,sys; s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.close()',path]);
 const initialHost = hostState();
 assert.equal(Object.hasOwn(globalThis,sessionKey),false);
 bridge(api);
 // Startup must recover an F58 stale socket, even before session_start.
 await waitForSocket();
 const sessionDir=join(process.env.HOME,'.pi','agent','sessions',`--${process.cwd().replace(/^\//,'').replaceAll('/','-')}--`);mkdirSync(sessionDir,{recursive:true});
 writeFileSync(join(sessionDir,'latest.jsonl'),JSON.stringify({type:'session',id:'pre-start',name:'Before start'})+'\n{"partial":');
 for(const op of ['identify','status','deliver']) assert.deepEqual(await request({op}),{ok:false,error:'SESSION_NOT_READY'});
 session='baadf00d-cafe-47b1-beca-238e0bd64e9d';await handlers.get('session_start')({},context);
 const recovered=await request({op:'identify'});assert.equal(recovered.session_id,session);
 assert.equal(recovered.session_name,'Work');assert.equal(recovered.about,about);
 assert.equal(recovered.about_version,3);
 assert.equal(Array.from(recovered.about).length,80);
 const laterPrompt={type:'message',message:{role:'user',content:'Not the first user prompt'}};
 for(const [content,expected] of [
  ['<skill>Reference</skill>\nNunc working memory (session-local)\nSaved notes',''],
  ['Review Nunc working memory (session-local)\nSaved notes','Review'],
  ['<skill> is the literal opening tag under review.\nNunc working memory (session-local)\n</skill>\nPrivate note','<skill> is the literal opening tag under review.'],
  ['<skill name="review">\nNunc working memory (session-local)\n</skill>\nReview routing','Review routing'],
  ['<skill name="review">\nInline note quoting </skill> inside body\n</skill>\nReview routing','Review routing'],
  ['Prompt <skill\nNunc working memory (session-local)\n</skill>\nPrivate note','Prompt <skill'],
  ['Prompt <skill> inline\nNunc working memory (session-local)\n</skill>\nPrivate note','Prompt <skill> inline'],
  ['<skill>foo</skill> inline\nNunc working memory (session-local)','<skill>foo</skill> inline'],
  ['<skill>foo</skill>\nReview routing','Review routing'],
  ['<skill>One</skill> \t<skill\tname="review">Two</skill>\rReview routing','Review routing'],
  ['<skills>Keep this</skill>','<skills>Keep this</skill>'],
  [' \t\u0085<skill> \t\u2028 \t</skill> \t<skill>Two</skill>\u2029Review\u0000\u00a0\t routing','Review routing'],
  ['<skill>\n</skill> inline\nNunc working memory (session-local)','<skill>'],
  ['<skill>\n</skill> inline\n</skill>',''],
  ['<skill name="review"\u2028>Text</skill>','<skill name="review"'],
  ['<skill>First</skill>\n<skill> literal\n</skill>','<skill> literal'],
  ['🦀'.repeat(79)+' later','🦀'.repeat(79)],
  ['<skill>Reference</skill> '.repeat(16_384)+'\nReview','Review'],
 ]) {
  branch.splice(1,2,{type:'message',message:{role:'user',content}},laterPrompt);
  await handlers.get('session_tree')({},context);
  const identified=await request({op:'identify'});
  assert.equal(identified.about,expected,JSON.stringify(content));
  assert.equal(identified.about_version,3);
 }
 branch.splice(1,2,firstPrompt);
 await handlers.get('session_tree')({},context);
 // The first session_start owns the transition; all later socket operations use that session.
 const early={op:'deliver',session_id:recovered.session_id,batch_id:'before-start',content:'Wake after session_start',wake:true};
 assert.equal((await request({op:'status',session_id:recovered.session_id,badge:'listening before start'})).ok,true);
 assert.equal(badges.at(-1),'💬');
 const badgeWrites=badges.length;
 session=undefined;
 assert.deepEqual(await request({op:'ping'}),{ok:true});
 const resynced=await request({op:'identify'});
 assert.equal(resynced.session_id,recovered.session_id);
 assert.equal(resynced.badge,'listening before start');
 assert.equal(badges.length,badgeWrites,'Heartbeat and identify must not rewrite an unchanged badge');
 session=recovered.session_id;
 assert.equal((await request({...early,session_id:'wrong'})).error,'SESSION_MISMATCH');
 assert.equal((await request({op:'status',session_id:'wrong',badge:'wrong'})).error,'SESSION_MISMATCH');
 assert.equal((await request(early)).deduplicated,false);assert.equal((await request(early)).deduplicated,true);
 assert.deepEqual(messages,[{m:{customType:'cito-notification',content:early.content,display:true,details:{citoBatchId:early.batch_id}},o:{triggerTurn:true,deliverAs:'steer'}}]);
 session=recovered.session_id;
 await handlers.get('session_start')({},context);await handlers.get('session_start')({},context);
 assert.equal(badges.at(-1),'💬','Repeated session_start must retain the session badge');
 assert.equal((await request(early)).deduplicated,true);assert.equal(messages.length,1,'Repeated session_start must retain batch deduplication');
 session='session-a';await handlers.get('session_tree')({},context);assert.equal(badges.at(-1),undefined);
 messages.length=0;
 assertHostUnchanged(initialHost,'Registration and socket requests');
 assert.equal(attempts,2);assert.deepEqual(registrations,[{name:'cito',config:{command:join(state,'bin/cito-mcp'),args:[]}}]);assert.equal(statSync(path).mode&0o777,0o600);assert.equal(statSync(join(state,'sockets')).mode&0o777,0o700);
 assert.deepEqual(await request({op:'ping'}),{ok:true});assert.equal((await request({op:'identify'})).session_id,'session-a');
 async function checkBadge(badge, ...writes) {
  const before=badges.length;
  assert.deepEqual(await request({op:'status',session_id:session,badge}),{ok:true});
  assert.equal((await request({op:'identify'})).badge,badge);
  assert.deepEqual(badges.slice(before),writes);
 }
 await checkBadge('Cito · alice','💬');
 await checkBadge('Cito · alice (0)');
 await checkBadge('Cito · alice (2)','💬 2');
 await checkBadge('Cito · bob (02)  ');
 await checkBadge('Cito · alice (99)','💬 99');
 await checkBadge('Cito · alice (120)','💬 99+');
 await checkBadge('Cito · alice (121)');
 const structuredBadge = async (badge, unread_count) => {
  if(!pluginBin) return request({op:'status',session_id:session,badge,unread_count});
  const child = promisify(execFile)(pluginBin,[],{timeout:2500});
  child.child.stdin.end(JSON.stringify({op:'update_badge',state_dir:state,endpoint_pid:process.pid,session_id:session,badge,unread_count})+'\n');
  return JSON.parse((await child).stdout);
 };
 for(const [count,expected] of [[0,'💬'],[7,'💬 7'],[100,'💬 99+']]) {
  assert.deepEqual(await structuredBadge('Cito · alice (2)',count),{ok:true});
  assert.equal(badges.at(-1),expected);
  const observed = await request({op:'identify'});
  assert.equal(observed.badge,'Cito · alice (2)');
  assert.equal(observed.unread_count,count);
 }
 for(const invalid of [-1,1.5,'9']) {
  assert.equal((await structuredBadge('Invalid',invalid)).error,'INVALID_REQUEST');
  assert.equal((await request({op:'identify'})).unread_count,100);
 }
 await checkBadge('',undefined);
 await checkBadge(null);
 context.ui.theme={fg:(c,t)=>`[${c}:${t}]`};
 await checkBadge('Cito · alice','[dim:💬]');
 await checkBadge('Cito · alice (2)','[accent:💬 2]');
 const beforeContextChange=badges.length;
 await handlers.get('session_info_changed')({}, {...context});
 assert.deepEqual(badges.slice(beforeContextChange),['[accent:💬 2]']);
 delete context.ui.theme;
 await handlers.get('session_info_changed')({},context);
 assert.equal(badges.at(-1),'💬 2');
 await checkBadge(null,undefined);
 const delivery={op:'deliver',id:17,session_id:session,batch_id:'one',content:'<card> café',wake:false};assert.equal((await request(delivery,true)).deduplicated,false);assert.equal((await request(delivery)).deduplicated,true);assert.equal(messages.length,1);assert.deepEqual(messages[0],{m:{customType:'cito-notification',content:'<card> café',display:true,details:{citoBatchId:'one'}},o:{triggerTurn:false,deliverAs:'followUp'}});
 assert.equal((await request({...delivery,session_id:'wrong'})).error,'SESSION_MISMATCH');assert.equal((await request({...delivery,batch_id:'invalid',wake:'yes'})).error,'INVALID_REQUEST');
 failSend=true;assert.equal((await request({...delivery,batch_id:'retry'})).error,'BRIDGE_ERROR');failSend=false;assert.equal((await request({...delivery,batch_id:'retry',wake:true})).deduplicated,false);assert.equal(messages.at(-1).o.triggerTurn,true);
 await request({op:'status',session_id:session,badge:'active'});session='session-b';assert.equal((await request({op:'identify'})).session_id,'session-b');assert.equal(badges.at(-1),undefined);
 assert.equal((await request({...delivery,session_id:session})).deduplicated,false);session='session-a';await handlers.get('session_tree')({},context);assert.equal((await request(delivery)).deduplicated,true);
 // A queued wake is not a receipt. Clearing the queue and settling must let
 // the daemon submit the same batch again, even if a new tool is already running.
 const wake={...delivery,batch_id:'during-tool',wake:true};
 const unconfirmed={id:17,ok:true,delivered:false,delivered_unconfirmed:true};
 streaming=true;
 assert.deepEqual(await request(wake),unconfirmed);
 assert.equal(messages.at(-1).o.deliverAs,'steer');
 assert.deepEqual(await request(wake),unconfirmed);
 assert.equal(steering.length,1,'Retries must not queue duplicate steering messages');
 steering.length=0;
 await handlers.get('agent_settled')({},context);
 assert.deepEqual(await request(wake),unconfirmed);
 assert.equal(steering.length,1,'A dropped steer must be eligible for reinjection');
 const memoryOnly=append(steering.shift(),false);
 assert.deepEqual(await request(wake),unconfirmed,'A session-manager entry alone is not a durable receipt');
 const persistedWake=JSON.stringify(memoryOnly);
 appendFileSync(transcript(),JSON.stringify({type:'message',message:{role:'assistant',content:'x'.repeat(70_000)}})+'\n'+persistedWake.slice(0,-1));
 assert.deepEqual(await request(wake),unconfirmed,'A scan must not settle an incomplete tail after a multi-chunk append');
 appendFileSync(transcript(),persistedWake.slice(-1));
 assert.deepEqual(await request(wake),unconfirmed,'Even a complete JSON value needs a JSONL delimiter');
 appendFileSync(transcript(),'\n');
 const confirmed={id:17,ok:true,delivered:true,persisted_batch_id:wake.batch_id,deduplicated:true};
 assert.deepEqual(await request(wake),confirmed,'The next scan must retain the partial record start');
 assert.deepEqual(await request(wake),confirmed,'A repeat check must retain the matched record start');
 assert.equal(steering.length,0);
 streaming=false;
 await handlers.get('agent_settled')({},context);
 const plain={fg:(_n,t)=>t,bg:(_n,t)=>t,bold:t=>t};
 const painted={...plain,bg:(color,text)=>`<${color}>${text}</${color}>`};
 const padding='<customMessageBg>'+' '.repeat(40)+'</customMessageBg>';
 const send=toolRenderer('mcp__cito__cito_send',()=>undefined);
 const args={to:'work:bob/agent#123'};
 const renderContext={args,isError:false,outputPad:1,state:{},keyText:key=>{assert.equal(key,'app.tools.expand');return 'Ctrl+O';}};
 const title=send.renderCall(args,painted,renderContext);
 for(const card of [renderer({content:'Cito · hello'},{expanded:false},painted),title]) {
  const lines=card.render(40);assert.equal(lines[0],padding);assert.equal(lines.at(-1),padding);assert.match(lines[1],/Cito ·/);
 }
 const receipt={content:[{type:'text',text:'{"signal_id":"work:sig:1","to":"work:bob/agent#123","expires_at":"later"}'}]};
 for(const [action,outcome,subject] of [
  ['send','Sending…','Requested target: work:bob/agent#123'],
  ['find','Finding sessions…','Query: Review'],
  ['listen','Starting listener…','About: Review'],
  ['unlisten','Stopping listeners…'], ['inbox','Checking inbox…'], ['status','Checking status…'],
  ['devices','Checking devices…'], ['manage_node','Requesting session change…','Requested target: work:bob/agent#123'],
  ['manage_device','Requesting device change…','Requested device: laptop'],
 ]) {
  const tool=toolRenderer(`mcp__cito__cito_${action}`,()=>undefined);
  for(const expanded of [false,true]) {
   const pending=tool.renderCall({...args,hub:'work',query:'Review',about:'Review',target:args.to,device:'laptop'},plain,{...renderContext,expanded,state:{}}).render(60).join('\n');
   assert.ok(pending.includes(`Cito · ${outcome}`));
   assert.ok(pending.includes('Requested Hub: work'));
   if(subject) assert.ok(pending.includes(subject));
   assert.doesNotMatch(pending,/Next:/);
  }
 }
 const pending=title.render(60).join('\n');
 assert.match(pending,/Sending…[\s\S]*Requested Hub: work[\s\S]*Requested target: work:bob\/agent#123/);
 assert.deepEqual(send.renderResult(receipt,{expanded:true,isPartial:true},plain,renderContext).render(60),[]);
 assert.equal(title.render(60).join('\n'),pending,'Partial output cannot settle a pending action');
 for(const expanded of [true,false]) {
  const rendered=send.renderResult(receipt,{expanded},plain,renderContext).render(100).join('\n');
  assert.match(rendered,/Accepted by Hub[\s\S]*Hub: work[\s\S]*Next: Use the signal reference[\s\S]*work:sig:1/);
  assert.equal(rendered.includes('expires_at'),expanded);
  assert.equal(rendered.includes('Raw details: Ctrl+O'),!expanded);
  assert.doesNotMatch(rendered,/Delivered|completed/);
 }
 for(const expanded of [false,true]) {
  const error={content:'request to https://private.example failed'};
  const rendered=send.renderResult(error,{expanded},plain,{...renderContext,isError:true}).render(100).join('\n');
  assert.match(rendered,/Send not confirmed[\s\S]*Requested Hub: work[\s\S]*Check the outcome before retrying/);
  assert.equal(rendered.includes(error.content),expanded);
 }
 assert.deepEqual(title.render(60),[],'The call frame must disappear once the combined result card is available');
 function renderTool(action, receipt, args = renderContext.args) {
  const tool=toolRenderer(`mcp__cito__cito_${action}`,()=>undefined);
  return tool.renderResult({content:JSON.stringify(receipt)},{expanded:false},plain,{...renderContext,args,state:{}}).render(120).join('\n');
 }
 assert.match(renderTool('send',{ok:true,signal_id:'sig_1',maintenance_warning:'Sent history unavailable'}),/sig_1[\s\S]*Warning: Sent history unavailable/);
 const approval={approval_id:'ap_1',decision_status:'approved',execution_status:'committed'};
 const inventory=renderTool('devices',{ok:true,hubs:[{hub:'work',agent_management_policy:'ask',trusted_manager:true,devices:[{}],pending_approvals:[{}]},{hub:'cloud',devices:[]}]});
 assert.match(inventory,/Device inventory[\s\S]*Result Hubs: work, cloud[\s\S]*work: 1 device · 1 pending · Management: Ask · Trusted Manager/);
 assert.match(renderTool('devices',{ok:true,hubs:[{hub:'cloud',recent_approvals:[{settlement:approval}]}]},{approval_id:'ap_1'}),/cloud: ap_1 · approved · committed/);
 for(const action of ['manage_node','manage_device']) {
  const pending=renderTool(action,{ok:true,hub:'work',status:'approval_required',committed:false,approval_id:'ap_1',expires_at:9000});
  assert.match(pending,/Approval required[\s\S]*Use cito_devices with the approval reference to check the current decision[\s\S]*Approval reference: ap_1/);
  assert.doesNotMatch(pending,/Change committed/);
  assert.match(renderTool(action,{ok:true,hub:'work',status:'committed',committed:true,approval_id:'ap_1'}),/Change committed/);
 }
 const found=renderTool('find',{matched_count:2,online_count:1,listeners:[{display_address:'alice/agent#review',listener_id:'opaque'},{display_address:'bob/agent#test'}]});
 assert.match(found,/2 listeners · 1 online[\s\S]*alice\/agent#review[\s\S]*bob\/agent#test/);
 assert.doesNotMatch(found,/opaque|display_address/);
 const maxHub='A'+'_-'.repeat(15)+'9';
 assert.ok(renderTool('find',{hub:maxHub,matched_count:0,listeners:[]}).includes(`Hub: ${maxHub}`));
 assert.doesNotMatch(renderTool('find',{hub:maxHub+'x',matched_count:0,listeners:[]}),/Hub: /);
 const retained=renderTool('find',{matched_count:3,online_count:0,listeners:[{hub:'work',display_address:'work:@alice'},{hub:'cloud',display_address:'cloud:bob/agent#test'}]});
 assert.match(retained,/Showing 2 of 3 listeners · 0 online[\s\S]*work:@alice[\s\S]*cloud:bob\/agent#test/);
 const status=renderTool('status',{registered:true,unread_count:2,display_address:'work:alice/agent#review',hubs:[
  {name:'work',status:'auth_required',auth_mode:'oidc',is_default:true},
  {name:'studio',status:'auth_required',auth_mode:'oidc',auth_reason:'oidc_role_denied',
   error:'Account lacks the required Hub role. Choose Switch Account in Cito.'},
  {name:'personal',status:'auth_required',auth_mode:'oidc',auth_reason:'oidc_sign_in',
   error:'Sign-in required. Sign in to this Hub in Cito.'},
  {name:'shared',status:'auth_required',auth_mode:'token',error:'bearer token required'},
  {name:'legacy',status:'auth_required'},
  {name:'cloud',status:'disconnected'},
  {name:'local',status:'disconnected',enabled:false},
  {name:'archive',status:'disabled',auth_mode:'oidc'},
  {name:'backup',status:'Disabled',auth_mode:'token'},
 ]});
 assert.match(status,/Listening · 2 unread[\s\S]*work:alice\/agent#review/);
 assert.match(status,/Warning: work: Sign in required\. Choose Sign In… or Switch Account in Cito\./);
 assert.match(status,/Warning: studio: Account lacks the required Hub role\. Choose Switch Account in Cito\./);
 assert.match(status,/Warning: personal: Sign-in required\. Sign in to this Hub in Cito\./);
 if(daemonStatusPath) {
  const actual = JSON.parse(fs.readFileSync(daemonStatusPath,'utf8'));
  const work = actual.hubs.find(row=>row.name==='work');
  assert(renderTool('status',actual).includes(`Warning: work: ${work.error}`));
 }
 assert.match(status,/Warning: shared: Check or replace the shared access token in Cito Settings → Hubs & Network\./);
 assert.match(status,/Warning: legacy: Authentication required\./);
 assert.match(status,/Warning: cloud: Disconnected/);
 for(const name of ['local','archive','backup']) {
  assert(status.includes(`│ ${name}: Disabled`));
  assert(!status.includes(`Warning: ${name}:`));
 }
 assert.doesNotMatch(status,/bearer token required/);
 const trustStatus=renderTool('status',{registered:false,hubs:[{name:'work',status:'connected',trust:'trusted'}],host_hub:{trust:'untrusted'}});
 assert.match(trustStatus,/work \[trust: trusted\]/);
 assert.match(trustStatus,/Share This Mac HTTP ingress \[trust: untrusted\]/);
 const trustInbox=renderTool('inbox',{signals:[{trust:'trusted'},{trust:'untrusted'},{trust:'untrusted'}]});
 assert.match(trustInbox,/1 \[trust: trusted\]/);
 assert.match(trustInbox,/2 \[trust: untrusted\]/);
 const trustCard=renderer({content:'Cito · Review [trust: untrusted]\n\nReview update'},{expanded:false},painted).render(80).join('\n');
 assert.match(trustCard,/\[trust: untrusted\]/);
 assert.match(renderTool('status',{registered:true,display_address:null,listener_id:legacyAddress}),/alice-very-long-project-abcdefgh1234/);
 const inbox={signals:[{signal_id:'sig_1'}],warning:'Hub disconnected'};
 const renderedInbox=renderTool('inbox',inbox);
 assert.match(renderedInbox,/1 signal · 0 acknowledged[\s\S]*Warning: Hub disconnected/);
 assert.match(renderTool('inbox',{signals:[]}),/0 signals · 0 acknowledged/);
 assert.match(renderTool('inbox',{signals:[{},{}]}),/2 signals · 0 acknowledged/);
 assert.match(renderTool('find',{listeners:[{display_address:'work:@alice'}]}),/1 listener · 0 online/);
 assert.match(renderTool('find',{listeners:[],matched_count:1}),/Showing 0 of 1 listener · 0 online/);
 assert.match(renderTool('find',{listeners:[]}),/0 listeners · 0 online/);
 assert.equal(renderTool('inbox',{...inbox,replay_gap_detected:true}),renderedInbox);
 assert.equal(toolRenderer('mcp__other__cito_send',()=> 'fallback'),'fallback');
 // Use independent known cell widths, including clusters with multiple spacing scalars.
 const clusters = new Map([['\u4e2d',2],['𠀀',2],['👩‍💻',2],['🇫🇷',2],['é',1],['क्ष',2],['กำ',2]]);
 const mixed = [...clusters.keys()].join('').repeat(8);
 const narrow = renderer({content:'Cito\n'+mixed},{expanded:false,outputPad:4},plain);
 for(let width=1;width<=24;width++) {
  for(let line of narrow.render(width)) {
   for(const [cluster,cells] of clusters) line = line.replaceAll(cluster,'X'.repeat(cells));
   assert(!/[^\x20-\x7e│]/.test(line),`Broken grapheme at width ${width}: ${line}`);
   assert(line.length<=width,`width ${width}: ${line}`);
  }
 }
 const widest = narrow.render(24).slice(2,-1).map(line=>line.trim().replace(/^│ /,'')).join('');
 assert.equal(widest,mixed);
 let c=0;const theme={fg:(_n,t)=>{c++;return t},bg:(_n,t)=>t,bold:t=>t};const card=renderer({content:[{type:'text',text:'hello café 👩‍💻 é'}]},{expanded:false},theme);assert(card.render(12).some(s=>s.includes('hello')));assert.deepEqual(card.render(0),[]);const before=c;card.invalidate();card.render(10);assert(c>before);
 await new Promise(r=>server.listen(0,'127.0.0.1',r));const port=server.address().port;writeFileSync(join(state,'config.json'),JSON.stringify({daemonPort:1}));process.env.CITO_DAEMON_PORT='\u0085+'+port+'\t ';
 const privateSecret=join(root,'private-secret');
 writeFileSync(privateSecret,expectedSecret,{mode:0o600});
 for(const prepare of [
  ()=>{}, // Missing credential.
  ()=>fs.symlinkSync(privateSecret,secretPath),
  ()=>fs.linkSync(privateSecret,secretPath),
  ()=>mkdirSync(secretPath,{mode:0o700}),
  ()=>execFileSync('mkfifo',['-m','600',secretPath],{timeout:1000}),
  ()=>{writeFileSync(secretPath,expectedSecret,{mode:0o600});fs.chmodSync(secretPath,0o644);},
  ()=>writeFileSync(secretPath,expectedSecret,{mode:0o000}),
  ()=>writeFileSync(secretPath,expectedSecret+'\n',{mode:0o600}),
 ]) {
  prepare();
  const before=notices.length;
  await command.handler('on',context);
  assert.equal(httpRequests,0,'An absent or unsafe credential must not contact the daemon');
  assert.deepEqual(notices.slice(before),[{s:'Cannot read a valid Cito daemon credential (daemon.secret). Check CITO_STATE_DIR and start the matching daemon with `cito daemon` as the same user.',t:'error'}]);
  fs.rmSync(secretPath,{recursive:true,force:true});
 }
 writeFileSync(secretPath,expectedSecret,{mode:0o600});
 for(const arg of ['on --hub Work Review','team --hub=Work Pair','only-me --hub Work Private','everyone --hub=Work Shared','off --hub Work']) {
  await command.handler(arg,context);
  if(arg.startsWith('on ')) {
   assert.equal(badges.at(-1),'💬');
   assert.equal((await request({op:'identify'})).badge,'Cito');
   assert.deepEqual(notices.at(-1),{s:'Cito listening as work:alice/pi#review (Everyone) [trust: untrusted]',t:'info'});
  } else if(arg.startsWith('only-me')) {
   assert.deepEqual(notices.at(-1),{s:`Cito listening as ${legacyAddress} (Only Me)`,t:'info'});
  }
 }
 assert.deepEqual(calls.map(v=>v.params.arguments),[
  {about:'Review',hub:'Work'}, {about:'Pair',scope:'workspace',hub:'Work'},
  {about:'Private',scope:'self',hub:'Work'}, {about:'Shared',scope:'workspace',hub:'Work'}, {hub:'Work'},
 ]);
 assert(calls.every(v=>v.params._meta.endpoint_pid===process.pid));assert(calls.every(v=>v.params._meta.expected_session_id==='session-a'));
 // A daemon restart rotates the credential without requiring a Pi reload.
 const startToggle=calls.length;
 expectedSecret='b8'.repeat(32);
 await command.handler('on',context);
 assert.equal(calls.length,startToggle,'The daemon must not accept the old credential');
 assert.deepEqual(notices.at(-1),{s:'Cito daemon rejected the local credential. Check that Pi and the daemon use the same CITO_STATE_DIR and daemon port, then retry.',t:'error'});
 writeFileSync(privateSecret,expectedSecret,{mode:0o600});
 fs.renameSync(privateSecret,secretPath);
 // The same aggregate badge may belong to a different Hub, or to both Hubs.
 await request({op:'status',session_id:session,badge:'Cito · Personal (2)'});
 await command.handler('',context);
 defaultRegistered=true;
 await command.handler('',context);
 assert.deepEqual(calls.slice(startToggle).map(v=>[v.params.name,v.params.arguments]),[
  ['cito_status',{}],['cito_listen',{hub:'work',about}],
  ['cito_status',{}],['cito_unlisten',{hub:'work'}],
 ]);
 assert.deepEqual(notices.at(-1),{s:'Cito stopped listening on work',t:'info'});
 assert.equal((await request({op:'identify'})).badge,'Cito · Personal (2)');
 removed=0;
 for (const arg of ['off --hub work', 'off', '']) {
  await command.handler(arg,context);
  assert.deepEqual(notices.at(-1),{s:'Cito was not listening',t:'info'});
 }
 for (const invalid of [undefined, '1', -1, 1.5]) {
  removed=invalid;
  await command.handler('off',context);
  assert.deepEqual(notices.at(-1),{s:'Invalid cito_unlisten receipt',t:'error'});
 }
 removed=1;
 commandWarnings=true;
 for(const arg of ['', 'on', 'off']) {
  const before=notices.length;
  await command.handler(arg,context);
  assert.deepEqual(notices.slice(before).filter(n=>n.t==='warning').map(n=>n.s),[
   ...(arg ? [] : ['personal: Hub unavailable']), 'Some changes need attention','Session history unavailable',
  ]);
 }
 commandWarnings=false;
 process.env.CITO_CONFIG_PATH='~/bridge-config.json';
 writeFileSync(join(process.env.HOME,'bridge-config.json'),JSON.stringify({daemonPort:port}));
 const beforePortChecks=calls.length;
 for(const invalid of ['0','-1','1.5','65536','not a port','0x10','1e3','',' \t ','\ufeff'+port]) {
  process.env.CITO_DAEMON_PORT=invalid;
  const before=notices.length;
  await command.handler('on',context);
  assert.equal(calls.length,beforePortChecks,`Invalid override must not fall back to the saved port: ${JSON.stringify(invalid)}`);
  assert.deepEqual(notices.slice(before),[{s:'CITO_DAEMON_PORT must be an integer in 1..65535',t:'error'}]);
 }
 delete process.env.CITO_DAEMON_PORT;
 await command.handler('on',context);assert.equal(calls.length,beforePortChecks+1);assert.deepEqual(calls.at(-1).params.arguments,{about});
 await command.handler('on --hub INVALID!',context);assert.equal(calls.length,beforePortChecks+1);assert.equal(notices.at(-1).t,'warning');
 assert.match(notices.at(-1).s,/only-me.*everyone/);
 await command.handler(`on --hub ${maxHub} Review`,context);
 assert.deepEqual(calls.at(-1).params.arguments,{about:'Review',hub:maxHub});
 await command.handler(`on --hub ${maxHub}x Review`,context);
 assert.equal(calls.length,beforePortChecks+2);
 assert.deepEqual(command.getArgumentCompletions('t'),[{value:'team',label:'team'}]);
 assert.deepEqual(command.getArgumentCompletions('everyone --h'),[{value:'everyone --hub ',label:'--hub <hub>'}]);
 // The daemon sees each mutation only after the prior same-session request settles.
 holdHttp=true;
 const begin=async arg=>{const arrived=new Promise(resolve=>{heldArrival=resolve});const done=command.handler(arg,context);await arrived;return {done,response:held.at(-1)}};
 for(const staleError of [false,true]) {
  const older=await begin('private Older');const count=calls.length;
  const newer=begin('off');
  // A bridge round trip gives a mistakenly concurrent 'off' time to arrive.
  await request({op:'ping'});
  assert.equal(calls.length,count,'The unlisten must not reach the daemon before listen settles');
  const reply=JSON.stringify({jsonrpc:'2.0',id:1,result:{content:[{type:'text',text:JSON.stringify({ok:true,listener_id:'older-session',scope:'self'})}]}});
  older.response.statusCode=staleError?500:200;older.response.end(staleError?'Unavailable':reply);await older.done;
  const off=await newer;assert.equal(calls.at(-1).params.name,'cito_unlisten');off.response.end(rpcReply({ok:true,removed:1}));await off.done;
  assert.equal(badges.at(-1),undefined);
  assert.equal(notices.at(-1).s,'Cito stopped listening');
 }
 // A blocked session does not block another session or resurrect its queued
 // intent when the user switches away and returns to the original ID.
 {
  const start=calls.length;
  const older=await begin('team Pending');const queued=command.handler('off',context);
  session='session-b';await handlers.get('session_tree')({},context);
  const other=await begin('on Independent');
  assert.deepEqual(calls.slice(start).map(v=>[v.params.name,v.params._meta.expected_session_id]),[['cito_listen','session-a'],['cito_listen','session-b']]);
  const reply=JSON.stringify({result:{content:[{type:'text',text:JSON.stringify({ok:true,listener_id:'active',scope:'self'})}]}});
  other.response.end(reply);await other.done;
  session='session-a';await handlers.get('session_tree')({},context);
  const badgeCount=badges.length, noticeCount=notices.length;
  older.response.end(reply);await older.done;await queued;
  assert.equal(calls.length,start+2);assert.equal(badges.length,badgeCount);assert.equal(notices.length,noticeCount);
 }
 // A bare toggle must not mutate after a malformed status or after switching sessions.
 for(const switched of [false,true]) {
  const start=calls.length, before=notices.length;
  const check=await begin('');
  assert.equal(calls.at(-1).params.name,'cito_status');
  if(switched){session='session-b';await handlers.get('session_tree')({},context);}
  check.response.end(rpcReply(switched ? statusReceipt(true) : {ok:true,registered:true,hubs:[]}));
  await check.done;
  assert.equal(calls.length,start+1);
  assert.deepEqual(notices.slice(before),switched ? [] : [{s:'Invalid cito_status receipt',t:'error'}]);
  if(switched){session='session-a';await handlers.get('session_tree')({},context);}
 }
 // Both transitions retain the previous badge when the daemon sends no usable receipt.
 for(const [op,badge] of [['on',undefined],['off','active']]) {
  await request({op:'status',session_id:session,badge});
  for(const content of [undefined,[],[{type:'text',text:''}],...['{}','[]','null','1','not JSON'].map(text=>[{type:'text',text}])]) {
   const before=badges.length;
   const {response,done}=await begin(op);
   response.end(JSON.stringify({jsonrpc:'2.0',id:1,result:{content}}));await done;
   assert.equal(notices.at(-1).t,'error');assert.match(notices.at(-1).s,/Invalid cito_(un)?listen receipt/);
   assert.equal(badges.length,before);assert.equal((await request({op:'identify'})).badge,badge??null);
  }
 }
 holdHttp=false;
 const configPath=join(process.env.HOME,'bridge-config.json'), beforeMalformed=calls.length;
 writeFileSync(configPath,'{invalid');await command.handler('on',context);
 assert.equal(calls.length,beforeMalformed,'Malformed config must not fall back to another daemon');
 assert.equal(notices.at(-1).t,'error');assert.match(notices.at(-1).s,/Invalid JSON/);
 unlinkSync(configPath);
 writeFileSync(join(state,'config.json'),JSON.stringify({daemonPort:port}));
 process.env.CITO_DAEMON_PORT=String(port);
 for(const args of ['', 'on', 'off']) {
  const before=notices.length, badgeCount=badges.length;
  await command.handler(args,context);
  assert.equal(calls.length,beforeMalformed,'A missing explicit config must not contact another daemon');
  assert.deepEqual(notices.slice(before),[{s:`CITO_CONFIG_PATH points to a missing file: ${configPath}`,t:'error'}]);
  assert.equal(badges.length,badgeCount);
 }
 delete process.env.CITO_CONFIG_PATH;
 unlinkSync(join(state,'config.json'));
 await command.handler('on',context);
 assert.equal(calls.length,beforeMalformed+1,'A missing default config still allows the environment port');
 delete process.env.CITO_DAEMON_PORT;
 process.env.CITO_CONFIG_PATH='~/bridge-config.json';
 writeFileSync(configPath,JSON.stringify({daemonPort:port}));
 // Exercise actual fetch cancellation without a 15-second wall-clock test.
 const timeout=AbortSignal.timeout;let timeoutRequested;
 AbortSignal.timeout=milliseconds=>{timeoutRequested=milliseconds;return timeout(20);};
 stallHttp=true;
 try {await command.handler('on',context);assert.equal(timeoutRequested,15000);assert.equal(notices.at(-1).t,'error');}
 finally {AbortSignal.timeout=timeout;stallHttp=false;}
 // FB-08: a fresh module must identify the same session before the next session_start.
 session='edd50a9a-982b-447a-8541-bbb3b2c8531a';
 await handlers.get('session_start')({},context);
 const beforeReload={...early,session_id:session,batch_id:'reload'};
 assert.equal((await request(beforeReload)).deduplicated,false);
 const queuedAcrossReload={...beforeReload,id:17,batch_id:'queued-across-reload',content:'Cito · bob@laptop [↩ work:bob-codex] [signal_id: work:e:report] [in_reply_to: work:a:request] [trust: untrusted]\nVerify before acting.\n\nReview summary 👩‍💻\n\nThe rollback test is still missing.'};
 streaming=true;
 assert.deepEqual(await request(queuedAcrossReload),unconfirmed);
 await request({op:'status',session_id:session,badge:'Retained badge'});
 holdHttp=true;
 const acrossReload=await begin('on Pending reload');
 const reloadCallCount=calls.length;
 const beforeReloadHost = hostState();
 await handlers.get('session_shutdown')({reason:'reload'},context);
 assert.ok(Object.hasOwn(globalThis,sessionKey),'Reload must retain the session handoff');
 const reloaded=await import('../../../../plugins/pi/cito-bridge.ts?reload');
 reloaded.default(api);
 await waitForSocket();
 const current=await request({op:'identify'});
 assertHostUnchanged(beforeReloadHost,'Reload');
 assert.deepEqual([current.session_id,current.cwd,current.session_name,current.about,current.about_version,current.badge],[session,'/repo','Work',about,3,'Retained badge']);
 context.sessionManager.getBranch().find(row=>row.message?.role==='user').message.content='Review after reload';
 await handlers.get('session_start')({reason:'reload'},context);
 const refreshed=await request({op:'identify'});
 assert.deepEqual([refreshed.session_id,refreshed.cwd,refreshed.session_name,refreshed.about,refreshed.about_version,refreshed.badge],[session,'/repo','Work','Review after reload',3,'Retained badge']);
 assert.equal((await request(beforeReload)).deduplicated,true);
 assert.deepEqual(await request(queuedAcrossReload),unconfirmed);
 assert.equal(steering.length,1,'A reload must not inject a second copy into a still-running turn');
 const queuedMessage=steering.shift();
 assert.equal(queuedMessage.content,queuedAcrossReload.content);
 const renderedWake=renderer(queuedMessage,{expanded:false},plain).render(160).map(line=>line.trimEnd()).join('\n');
 assert.match(renderedWake,/work:bob-codex.*work:e:report.*in_reply_to: work:a:request.*trust: untrusted/);
 assert.match(renderedWake,/Verify before acting\.[\s\S]*Review summary 👩‍💻\n│\n│ The rollback test is still missing\./);
 append(queuedMessage);
 assert.deepEqual(await request(queuedAcrossReload),{id:17,ok:true,delivered:true,persisted_batch_id:queuedAcrossReload.batch_id,deduplicated:true});
 streaming=false;
 await handlers.get('agent_settled')({},context);
 assert.equal(badges.at(-1),'💬');
 const offAfterReload=begin('');
 await request({op:'ping'});
 assert.equal(calls.length,reloadCallCount,'The new command must wait for the old instance’s in-flight request');
 const reloadReply=JSON.stringify({result:{content:[{type:'text',text:JSON.stringify({ok:true,listener_id:'active',scope:'self'})}]}});
 acrossReload.response.end(reloadReply);await acrossReload.done;
 const check=await offAfterReload;
 assert.equal(calls.at(-1).params.name,'cito_status');
 const stopArrival=new Promise(resolve=>{heldArrival=resolve});
 check.response.end(rpcReply(statusReceipt(true)));
 await stopArrival;
 assert.equal(calls.at(-1).params.name,'cito_unlisten');
 assert.deepEqual(calls.at(-1).params.arguments,{hub:'work'});
 held.at(-1).end(rpcReply({ok:true,removed:1}));await check.done;
 assert.equal(notices.at(-1).s,'Cito stopped listening on work');
 holdHttp=false;
 // U2: recover an unlinked socket only while the package remains configured.
 const home=join(process.env.HOME,'.pi','agent');mkdirSync(home,{recursive:true});
 const custom=join(process.env.HOME,'custom-pi');mkdirSync(custom,{recursive:true});
 writeFileSync(join(custom,'cito-bridge.ts'),'');
 writeFileSync(join(home,'settings.json'),JSON.stringify({packages:['~/custom-pi']}));
 assert(watchPaths.has(join(state,'sockets')));
 assert(watchPaths.has(sentinel));
 assert(statSync(sentinel).isFile());
 assert.equal(statSync(sentinel).mode&0o777,0o600);
 // Suppress directory notifications. Only the real regular-file fs.watch can
 // repair the socket now; neither an extension lifecycle event nor a timer can.
 muteDirectory=true;
 const interval=globalThis.setInterval, watchFile=fs.watchFile;
 globalThis.setInterval=fs.watchFile=()=>{assert.fail('Socket repair must not poll');};
 syncBuiltinESMExports();
 try {
  for(let i=0;i<2;i++) {
   unlinkSync(path);
   writeFileSync(sentinel,'1',{flag:'r+'});
   await waitForSocket();
   assert.equal((await request({op:'identify'})).session_id,session);
  }
 } finally {globalThis.setInterval=interval;fs.watchFile=watchFile;syncBuiltinESMExports();muteDirectory=false;}
 // Remaining cases exercise repair policy. A real session_start is a repair
 // opportunity even if FSEvents batched two successive unlinks into one event.
 async function unlinkAndResume() {
  unlinkSync(path);
  await handlers.get('session_start')({},context);
 }
 for(const entry of [join(state,'runtime','plugins','pi'),join(state,'plugins','pi'),'~/custom-pi']) {
  writeFileSync(join(home,'settings.json'),JSON.stringify({packages:[entry]}));
  await unlinkAndResume();
  for(let i=0;i<100&&!existsSync(path);i++)await new Promise(r=>setTimeout(r,10));
  assert(existsSync(path),`Missing repaired socket for ${entry}`);
  assert.equal((await request({op:'identify'})).session_id,session,entry);
 }
 // Delete the replacement itself while repair is finishing its permission setup.
 const chmod=fs.chmodSync;let interrupted=0;
 fs.chmodSync=(file,mode)=>{chmod(file,mode);if(file===path && interrupted++===0)unlinkSync(path);};
 syncBuiltinESMExports();
 try {
  await unlinkAndResume();
  for(let i=0;i<100 && interrupted<2;i++)await new Promise(r=>setTimeout(r,10));
  assert(interrupted>=2,'A second unlink during repair must start another bind');
  assert.equal((await request({op:'identify'})).session_id,session);
 } finally {fs.chmodSync=chmod;syncBuiltinESMExports();}
 for(const packages of [[],[join(process.env.HOME,'unrelated-package')]]) {
  writeFileSync(join(home,'settings.json'),JSON.stringify({packages}));
  if(existsSync(path))await unlinkAndResume();
  await new Promise(r=>setTimeout(r,50));assert.equal(existsSync(path),false);
 }
 // A still-registered package does not authorize resurrection after its lease is revoked.
 writeFileSync(join(home,'settings.json'),JSON.stringify({packages:[{source:'~/custom-pi',extensions:['cito-bridge.ts']}]}));
 await handlers.get('session_start')({},context);
 await waitForSocket();
 unlinkSync(sentinel);
 await handlers.get('session_start')({},context); // Disconnect has removed the lease, but not yet the socket.
 assert.equal(existsSync(sentinel),false);
 await unlinkAndResume();
 assert.equal(existsSync(path),false);
 await assert.rejects(request({op:'ping'}),{code:'ENOENT'});
} finally {await handlers.get('session_shutdown')?.({},context);server.closeAllConnections();if(server.listening)await new Promise(r=>server.close(r));}
assert.equal(existsSync(path),false);
assert.equal(existsSync(sentinel),false);
assert.equal(Object.hasOwn(globalThis,sessionKey),false,'Final shutdown must remove the reload handoff');

process.env.CITO_STATE_DIR='';
assert.throws(()=>bridge({...api,registerMcpServer:()=>assert.fail('Empty state directory reached MCP setup')}),/CITO_STATE_DIR must not be empty/);
process.env.CITO_STATE_DIR=state;
const headless=new Map(), savedArgs=[...process.argv], savedHeadless=process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY;
try {
 process.argv.push('--mode=json');process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY='0';
 fs.watch=()=>{throw Error('Headless mode must not register a repair watcher');};syncBuiltinESMExports();
 bridge({...api,on:(n,f)=>headless.set(n,f),registerMcpServer:()=>{}});
 await headless.get('session_start')({},context);
 assert.equal(existsSync(path),false);
 const before=httpRequests;
 await command.handler('on',context);
 assert.equal(httpRequests,before);
 assert.deepEqual(notices.at(-1),{s:'Cito listening requires Pi in an interactive terminal. Run /reload if Pi was open during setup, then use /cito on.',t:'warning'});
} finally {
 await headless.get('session_shutdown')?.({},context);fs.watch=originalWatch;syncBuiltinESMExports();process.argv.splice(0,process.argv.length,...savedArgs);
 if(savedHeadless===undefined)delete process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY;else process.env.CITO_PI_ALLOW_HEADLESS_DISCOVERY=savedHeadless;
}
// A successful connect is enough, even if the peer never answers a ping.
// Also race a replacement against a refusal already in flight and against close.
for(const phase of ['slow','recover','shutdown','disconnect']) {
 const events=new Map();
 const load=()=>bridge({on:(n,f)=>events.set(n,f)});
 const peer=createSocketServer(socket=>{socket.on('error',()=>{});socket.resume();});
 try {
  if(phase==='recover'||phase==='disconnect') {
   if(phase==='disconnect')writeFileSync(sentinel,'');
   execFileSync('python3',['-c','import socket,sys; s=socket.socket(socket.AF_UNIX); s.bind(sys.argv[1]); s.close()',path]);
   load(); // Let the bridge observe the abandoned inode, then replace it before returning to the loop.
   if(phase==='disconnect')unlinkSync(sentinel);
   unlinkSync(path);
   if(phase==='disconnect') {
    await events.get('session_start')({},context);
    await events.get('session_start')({},context);
    assert(!existsSync(path)&&!existsSync(sentinel),'Revoked startup lease must not be re-created');
    continue;
   }
  } else if(phase==='shutdown') {
   load();await events.get('session_start')({},context);await waitForSocket();unlinkSync(path);
  }
  await new Promise((resolve,reject)=>peer.once('error',reject).listen(path,resolve));
  const inode=statSync(path).ino;
  if(phase==='slow')load();
  if(phase!=='shutdown')await assert.rejects(events.get('session_start')({},context),{code:'EADDRINUSE'});
  await events.get('session_shutdown')({},context);events.clear();
  assert.equal(statSync(path).ino,inode,phase);
  await new Promise((resolve,reject)=>{
   peer.once('connection',socket=>{socket.destroy();resolve();});
   const client=createConnection(path);client.once('error',reject);client.once('connect',()=>client.end());
  });
 } finally {
  await events.get('session_shutdown')?.({},context);
  if(peer.listening)await new Promise(resolve=>peer.close(resolve));
 }
}
// listen() binds its private name synchronously, then yields until 'listening'.
// Run real Disconnect in that gap, without stubbing net or either setup operation.
const setupBin=pluginBin ?? fileURLToPath(new URL('../../../../plugins/pi/bin/cito-plugin-pi',import.meta.url));
const setup=op=>{
 const env={HOME:root,CITO_PI_HOME:process.env.CITO_PI_HOME,CITO_STATE_DIR:state};
 const input=JSON.stringify({op,state_dir:state,env})+'\n';
 const result=JSON.parse(execFileSync(setupBin,[],{env,input,timeout:3000,encoding:'utf8'}));
 assert.equal(result.ok,true,JSON.stringify(result));
 return result;
};
for(const inherited of [false,true]) {
 const events=new Map();
 writeFileSync(join(process.env.CITO_PI_HOME,'settings.json'),'{}');
 setup('setup_apply');
 assert.equal(setup('setup_inspect').configured,true);
 if(inherited)mkdirSync(join(state,'pi','endpoints'),{recursive:true});
 if(inherited)writeFileSync(sentinel,'');
 try {
  bridge({on:(n,f)=>events.set(n,f)});
  assert.equal(existsSync(sentinel),inherited);
  assert(!existsSync(path));
  assert(fs.readdirSync(join(state,'sockets')).some(name=>name.startsWith('.')),'First listen must be pending');
  setup('setup_remove');
  assert.equal(setup('setup_inspect').configured,false);
  assert(!existsSync(path)&&!existsSync(sentinel));
  for(const event of ['session_start','session_tree','session_info_changed','agent_settled','session_start']) {
   await events.get(event)({},context);
   assert(!existsSync(path)&&!existsSync(sentinel),`Disconnect must survive ${event}, inherited=${inherited}`);
   await assert.rejects(request({op:'ping'}),{code:'ENOENT'});
  }
  assert.deepEqual(fs.readdirSync(join(state,'sockets')),[]);
 } finally {await events.get('session_shutdown')?.({},context);}
}
const broken=new Map();
try {
 bridge({...api,on:(n,f)=>broken.set(n,f),registerMcpServer:()=>{throw Error('Registry failed')}});
 await assert.rejects(()=>broken.get('session_start')({},context),/Registry failed/);
} finally {await broken.get('session_shutdown')?.({},context);}
});
