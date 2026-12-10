// Exercise the shipped resource with a parent host that can reorder JSON-RPC replies.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
const html = readFileSync(0, 'utf8');
let activeElement;
class Element {
  children = []; textContent = ''; disabled = false;
  append(child) { child.parent = this; this.children.push(child); }
  remove() { this.parent.children = this.parent.children.filter(child => child !== this); }
  replaceChildren(...children) { this.children = children; }
  add(child) { this.append(child); }
  setAttribute() {}
  focus() { activeElement = this; }
  select() {}
}
const elements = new Map([...html.matchAll(/\bid="(\w+)"/g)].map(([,id]) => [id, new Element()]));
const el = id => elements.get(id);
const frames = [];
let receive, tick, resolveCopy, rejectCopy;
const parent = {postMessage: f => frames.push(f)};
const boot = () => vm.runInNewContext(html.match(/<script>([\s\S]+?)<\/script>/)[1], {
  window:{parent, addEventListener:(_,cb) => {receive = cb;}},
  document:{getElementById:el,createElement:() => new Element()}, Option:Element,
  navigator:{clipboard:{writeText:() => new Promise((resolve,reject) => {resolveCopy = resolve; rejectCopy = reject;})}},
  setTimeout(){}, clearTimeout(){}, setInterval(cb){ tick = cb; }, clearInterval(){ tick = null; }
});
boot();
const emit = f => receive({source:parent,origin:'https://host.example.com',data:{jsonrpc:'2.0',...f}});
const reply = async (request, result) => { emit({id:request.id,result}); await new Promise(setImmediate); };
await reply(frames.shift(), {hostCapabilities:{message:{}}});
assert.equal(frames.shift().method,'ui/notifications/initialized');
const nodes = ['A','B'].map(session => ({session,listener_id:session,about:'initial'}));
emit({method:'ui/notifications/tool-result',params:{structuredContent:{ok:true,nodes,session:'A'}}});
const first = frames.shift();
const choose = session => { el('sessions').value = session; el('sessions').onchange(); return frames.shift(); };
const second = choose('B'), third = choose('A');
const state = text => ({structuredContent:{about:'revised',acked_signal_ids:[],expired_signal_ids:[],unread_signals:[{seq:1,signal_ref:text,message:text,wake_prompt:'Wake: '+text}],total_unread_count:1}});
await reply(third,state('current'));
await reply(first,state('stale A'));
await reply(second,state('stale B'));
const [card] = el('signals').children;
assert.equal(el('signals').children.length,1);
assert.equal(card.children.find(c => c.textContent === 'current')?.textContent,'current');
const deliver = card.children.at(-1).children[0];
assert.equal(deliver.disabled,false);
deliver.onclick();
const sending = frames.shift();
assert.equal(sending.method,'ui/message');
tick(); await reply(frames.shift(),state('current'));
assert.equal(deliver.disabled,true); // Polling cannot submit a second delivery while the first is pending.
el('renew').onclick();
const renew = frames.shift(); assert.equal(renew.params.arguments.about,'revised');
await reply(renew,{structuredContent:{ok:true}});
await reply(frames.shift(),{isError:true,structuredContent:{error_code:'BINDING_REQUIRED',message:'Select a session'}});
assert.equal(deliver.disabled,true);
assert.match(el('notice').textContent,/binding lost/i);
assert.equal(card.children[2].textContent,'Unread');
assert.equal(el('signals').children.length,1);
// A bounded recovery page can omit a previously displayed unread signal.
tick(); const page = state('current'); page.structuredContent.unread_signals = [];
await reply(frames.shift(),page);
await reply(sending,{});
assert.equal(el('signals').children[0],card);
assert.equal(deliver.disabled,true);
tick(); await reply(frames.shift(),state('current'));
assert.equal(deliver.disabled,false);

for (const complete of [() => resolveCopy(), () => rejectCopy(Error('Clipboard unavailable'))]) {
  const copy = el('signals').children[0].children.at(-1).children[2].onclick();
  await reply(choose('B'),state('other'));
  const notice = el('notice').textContent;
  complete(); await copy;
  assert.equal(el('notice').textContent,notice);
  assert.equal(el('manual').hidden,true);
  assert.equal(el('copyText').value,'');
  assert.notEqual(activeElement,el('copyText'));
  await reply(choose('A'),state('current'));
}

const [,copyWake,copyMessage] = el('signals').children[0].children.at(-1).children;
const denied = copyWake.onclick();
rejectCopy(Error('Clipboard unavailable')); await denied;
assert.equal(el('manual').hidden,false);
assert.equal(el('copyText').value,'Wake: current');
assert.equal(el('notice').textContent,'Use your system copy command.');
assert.equal(activeElement,el('copyText'));
copyMessage.focus();
const copied = copyMessage.onclick();
resolveCopy(); await copied;
assert.equal(el('manual').hidden,true);
assert.equal(el('copyText').value,'');
assert.equal(el('notice').textContent,'Copied');
assert.equal(activeElement,copyMessage);

// Two copy intents on the same card may settle in reverse order.
for (const staleSucceeds of [false,true]) {
  const older = copyWake.onclick();
  const settleOlder = staleSucceeds ? resolveCopy : rejectCopy;
  const newer = copyMessage.onclick();
  rejectCopy(Error('Clipboard unavailable')); await newer;
  assert.equal(el('manual').hidden,false);
  assert.equal(el('copyText').value,'current');
  assert.equal(activeElement,el('copyText'));
  copyMessage.focus();
  settleOlder(); await older;
  assert.equal(el('copyText').value,'current');
  assert.equal(el('notice').textContent,'Use your system copy command.');
  assert.equal(activeElement,copyMessage);
}

const [url,otherUrl,dbPath] = process.argv.slice(2);
if (url) {
  // Only the parent host contacts these fixture endpoints, never the resource VM.
  const rpc = async (frame, endpoint = url) => {
    const response = await fetch(endpoint,{method:'POST',headers:{'Content-Type':'application/json',
      Accept:'application/json, text/event-stream', ...(endpoint === otherUrl ? {Authorization:'Bearer fixture'} : {})},
      body:JSON.stringify(frame)});
    assert.equal(response.status,200);
    const result = (await response.json()).result;
    assert.ok(result); return result;
  };
  const tool = async (name,args,endpoint) => {
    const result = await rpc({jsonrpc:'2.0',id:1,method:'tools/call',params:{name,arguments:args}},endpoint);
    assert.equal(result.structuredContent.ok,true,JSON.stringify(result)); return result;
  };
  const listen = () => tool('cito_listen',{session:'inbox',scope:'workspace',about:'Review requests'});
  const initial = await listen();
  const sent = [];
  for (const message of ['expired','active','acknowledged']) {
    const result = await tool('cito_send',{to:initial.structuredContent.scoped_id,message},otherUrl);
    sent.push(result.structuredContent.signal_id);
  }
  const bind = params => emit({method:'ui/notifications/tool-result',params});
  const poll = async endpoint => {
    const frame = frames.shift(); assert.equal(frame.params.name,'cito_poll');
    const result = await rpc(frame,endpoint); await reply(frame,result); return result.structuredContent;
  };
  bind(initial);
  assert.equal(el('signals').children.length,0); // Different listener.
  assert.equal((await poll()).total_unread_count,3);
  const cards = [...el('signals').children];
  assert.deepEqual(cards.map(c => c.children[3].textContent),['expired','active','acknowledged']);
  const button = card => card.children.at(-1).children[0];
  tick(); assert.equal((await poll(otherUrl)).error_code,'BINDING_REQUIRED');
  assert.ok(cards.every(card => button(card).disabled));
  const {DatabaseSync} = await import('node:sqlite');
  const db = new DatabaseSync(dbPath);
  try { assert.equal(db.prepare('UPDATE hub_signals SET created_ms=0 WHERE signal_id=?').run(sent[0]).changes,1); }
  finally { db.close(); }
  const ack = await tool('cito_inbox',{session:'inbox',ack_ids:[sent[2]]});
  assert.equal(ack.structuredContent.acked_count,1);
  const rebound = await listen();
  assert.equal(rebound.structuredContent.binding_generation,initial.structuredContent.binding_generation);
  bind(rebound);
  const recovered = await poll();
  assert.deepEqual(recovered.unread_signals.map(s => s.signal_id),[sent[1]]);
  assert.equal(el('signals').children.length,2);
  assert.equal(el('signals').children[0],cards[0]);
  assert.equal(el('signals').children[1],cards[1]);
  assert.equal(cards[0].children[2].textContent,'Expired — not confirmed as handled');
  assert.equal(button(cards[0]).disabled,true);
  assert.equal(button(cards[1]).disabled,false);

  await tool('cito_unlisten',{session:'inbox'});
  const replacement = await listen();
  assert.notEqual(replacement.structuredContent.binding_generation,initial.structuredContent.binding_generation);
  bind(replacement);
  assert.equal(el('signals').children.length,0); // Same listener, new generation.
  await poll();
}
tick(); const last = frames.shift();
emit({id:90,method:'ui/resource-teardown'});
await reply(last,state('late'));
assert.equal(el('signals').children.length,0);
assert.equal(frames.shift().id,90);
for (const response of [{result:{hostCapabilities:{}}},{error:{message:'Late initialize failure'}}]) {
  boot();
  const init = frames.shift();
  assert.equal(init.method,'ui/initialize');
  emit({id:91,method:'ui/resource-teardown'});
  assert.equal(frames.shift().id,91);
  const summary = el('summary').textContent;
  emit({id:init.id,...response}); await new Promise(setImmediate);
  emit({method:'ui/notifications/tool-result',params:{structuredContent:{ok:true,nodes,session:'A'}}});
  assert.deepEqual(frames,[]);
  assert.equal(el('summary').textContent,summary);
  assert.equal(tick,null);
}
