// Exercise the shipped resource with a parent host that can reorder JSON-RPC replies.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
const [url,otherUrl,dbPath] = process.argv.slice(2);
// The native test supplies the actual resource over stdin. Direct Node runs
// exercise the same inline code without a running Hub or a Cargo build.
const html = url ? readFileSync(0, 'utf8') : readFileSync(
  new URL('../../src/core/hub/mcp_app.rs',import.meta.url),'utf8'
).match(/r##"(<!doctype html>[\s\S]+?)"##;/)[1];
const markup = html.split('<script>')[0];
const script = html.match(/<script>([\s\S]+?)<\/script>/)[1];
assert.doesNotMatch(script,/\b(?:classList|dataset|querySelector\w*)\b/);
assert.doesNotMatch(html,/Prompt Guard: Protected \(Fenced\)/);
assert.match(markup,/<textarea\b[^>]*id="copyText"[^>]*\breadonly\b/);
assert.match(markup,/<summary>Session &amp; lease<\/summary>/);
assert.match(markup,/<summary>How drafts work<\/summary>/);
assert.equal([...markup.matchAll(/sender content is quoted/g)].length,1);
const policies = [...html.matchAll(/<meta\s+http-equiv="Content-Security-Policy"\s+content="([^"]+)"\s*>/gi)];
assert.equal(policies.length, 1);
assert.ok(policies[0].index < html.indexOf('<script>'), 'CSP must precede executable content');
assert.deepEqual(policies[0][1].split(';').map(s => s.trim()).filter(Boolean).sort(), [
  "base-uri 'none'", "default-src 'none'", "form-action 'none'",
  "script-src 'unsafe-inline'", "style-src 'unsafe-inline'",
]);
let activeElement;
class Element {
  children = []; textContent = ''; disabled = false; open = false;
  constructor(tag) { this.tag = tag; }
  append(child) { child.parent = this; this.children.push(child); }
  remove() { this.parent.children = this.parent.children.filter(child => child !== this); }
  replaceChildren(...children) { this.children = []; for (const child of children) this.append(child); }
  add(child) { this.append(child); }
  setAttribute(key,value) { this[key] = value; }
  focus() { activeElement = this; }
  select() { this.selection = this.value; }
}
const elements = new Map([...markup.matchAll(/<(\w+)\b[^>]*\bid="(\w+)"[^>]*>/g)].map(([tag,kind,id]) => {
  const node = new Element(kind);
  node.hidden = /\bhidden\b/.test(tag);
  node.disabled = /\bdisabled\b/.test(tag);
  return [id,node];
}));
const el = id => elements.get(id);
const child = (node,tag) => node.children.find(n => n.tag === tag);
const drafts = node => node.children.find(n => n.role === 'status');
const actions = node => node.children.find(n => n.className === 'actions').children;
const draftButton = node => actions(node)[0];
const message = node => child(node,'pre').textContent;
const details = node => child(node,'details');
function visibleText(node) {
  if (node.hidden) return '';
  const children = node.tag === 'details' && !node.open ? [child(node,'summary')] : node.children;
  return [node.textContent,...children.map(visibleText)].join(' ');
}
const frames = [];
let receive, tick, resolveCopy, rejectCopy, requestTimeout;
const waitForHost = () => new Promise(setImmediate);
const hostOrigin = 'https://host.example.com';
let expectedTarget;
const parent = {postMessage(frame, target) {
  assert.equal(target, expectedTarget, frame.method ?? `reply ${frame.id}`);
  frames.push(frame);
}};
const boot = () => {
  expectedTarget = '*';
  return vm.runInNewContext(script, {
  window:{parent, addEventListener:(_,cb) => {receive = cb;}},
  document:{getElementById:el,createElement:tag => new Element(tag)}, Option:Element,
  navigator:{clipboard:{writeText:() => new Promise((resolve,reject) => {resolveCopy = resolve; rejectCopy = reject;})}},
  setTimeout(cb){ requestTimeout = cb; }, clearTimeout(){}, setInterval(cb){ tick = cb; }, clearInterval(){ tick = null; }
  });
};
boot();
const emit = (f, envelope = {}) => receive({source:parent,origin:hostOrigin,data:{jsonrpc:'2.0',...f},...envelope});
const reply = async (request, result) => {
  if (request.method === 'ui/initialize') expectedTarget = hostOrigin;
  emit({id:request.id,result}); await waitForHost();
};
const init = frames.shift();
assert.equal(init.method,'ui/initialize');
const fakeHost = {id:init.id,result:{hostCapabilities:{}}};
const foreign = 'https://other.example.com';
// A sibling window cannot finish initialization, and an unrelated reply from
// the parent cannot establish its origin before the correlated initialize reply.
emit(fakeHost,{source:{},origin:foreign});
emit({...fakeHost,id:999},{origin:foreign});
emit({...fakeHost,jsonrpc:'1.0'},{origin:foreign});
await waitForHost();
assert.deepEqual(frames,[]);
assert.equal(tick,undefined);
await reply(init, {hostCapabilities:{message:{}}});
assert.equal(frames.shift().method,'ui/notifications/initialized');
assert.match(el('summary').textContent,/No session yet.*cito_listen/);
assert.equal(el('empty').hidden,true);
assert.equal(el('signals').hidden,true);
const nodes = ['A','B'].map(session => ({session,listener_id:session,binding_generation:1,
  scoped_id:'work:c_'+session,display_address:'work:alice/mcp#'+session}));
const bind = params => emit({method:'ui/notifications/tool-result',params});
const status = session => bind({structuredContent:{ok:true,nodes,session}});
status('A');
assert.equal(el('summary').textContent,'Checking inbox…');
assert.equal(el('empty').hidden,true);
assert.equal(el('addressRow').hidden,true);
const first = frames.shift();
const choose = session => { el('sessions').value = session; el('sessions').onchange(); return frames.shift(); };
const second = choose('B'), third = choose('A');
const state = text => ({structuredContent:{acked_signal_ids:[],expired_signal_ids:[],unread_signals:[{seq:1,watch_id:text,signal_ref:'signal/work:sig_'+text,
  message:text,wake_prompt:'Wake: '+text,trust:'untrusted',from:{title:'Alice',listener_id:'sender_fixture'},
  created_at_ms:Date.now()-120_000}],total_unread_count:1,route_trust:'untrusted'}});
const beforeUntrusted = el('summary').textContent;
for (const envelope of [{origin:foreign},{origin:'null'},{source:{}}]) {
  emit({id:third.id,result:state('foreign result')},envelope);
  emit({method:'ui/notifications/tool-result',params:{structuredContent:{ok:true,nodes,session:'B'}}},envelope);
  emit({id:99,method:'ui/resource-teardown'},envelope);
}
await waitForHost();
assert.deepEqual(frames,[]);
assert.equal(el('summary').textContent,beforeUntrusted);
assert.equal(el('signals').children.length,0);
assert.equal(el('sessions').value,'A');
await reply(third,state('current'));
await reply(first,state('stale A'));
await reply(second,state('stale B'));
const [card] = el('signals').children;
assert.equal(el('signals').children.length,1);
assert.equal(card.children.find(c => c.textContent === 'current')?.textContent,'current');
const deliver = draftButton(card);
assert.equal(el('address').textContent,nodes[0].display_address);
assert.equal(el('summary').textContent,'● Connected');
assert.equal(el('protected').hidden,false);
assert.equal(el('unreadCount').textContent,'1 unread');
assert.equal(el('unreadCount').hidden,false);
assert.match(visibleText(card),/Alice.*Unread.*2 minutes ago/);
assert.doesNotMatch(visibleText(card),/Protected|sender_fixture|sig_/);
assert.equal(child(details(card),'summary').textContent,'Details & Copy Message');
assert.equal(details(card).open,false);
assert.equal(deliver.textContent,'Prepare Draft');
assert.equal(deliver.className,'primary');
assert.equal(actions(card)[1].textContent,'Copy Prompt');
assert.equal(actions(card)[1].className,'');
assert.doesNotMatch(markup,/cito_inbox\(|Renew lease/);
assert.equal(deliver.disabled,false);
deliver.onclick();
const sending = frames.shift();
assert.equal(sending.method,'ui/message');
assert.match(drafts(card).textContent,/Preparing draft/);
tick(); await reply(frames.shift(),state('current'));
assert.equal(deliver.disabled,true); // Polling cannot submit a second delivery while the first is pending.
deliver.onclick();
assert.deepEqual(frames,[]);
await reply(sending,{isError:true});
assert.match(drafts(card).textContent,/refused to prepare a draft/);
assert.equal(deliver.textContent,'Try preparing again');
const uncertain = deliver.onclick();
const timedOut = frames.shift();
requestTimeout(); await uncertain;
assert.match(drafts(card).textContent,/outcome unknown.*Check chat before retrying or pasting/);
assert.equal(deliver.textContent,'I checked chat — try again');
await reply(timedOut,{});
assert.match(drafts(card).textContent,/outcome unknown/);
assert.deepEqual(frames,[]); // Unknown must not automatically stage another draft.
const trusted = state('current'); trusted.structuredContent.route_trust = 'trusted';
tick(); await reply(frames.shift(),trusted);
assert.equal(el('protected').hidden,true);
tick(); emit({id:frames.shift().id,error:{message:'Hub temporarily offline'}}); await new Promise(setImmediate);
assert.equal(deliver.disabled,true);
assert.match(el('summary').textContent,/Offline.*Retrying automatically/);
assert.equal(el('signals').children.length,0);
for (const id of ['signals','addressRow','empty','protected','unreadCount','oversized']) assert.equal(el(id).hidden,true,id);
assert.equal(el('copyNode').disabled,true);
assert.ok([...actions(card),child(details(card),'button')].every(b => b.disabled));
tick(); await reply(frames.shift(),state('current'));
assert.equal(deliver.disabled,false);
assert.equal(deliver.textContent,'I checked chat — try again');
const sendAgain = async (button, previous) => {
  assert.equal(button.textContent,'Prepare Draft Again');
  assert.equal(button.hidden,false);
  assert.equal(button.disabled,false);
  const attempt = button.onclick();
  const request = frames.shift();
  assert.equal(request.method,'ui/message');
  assert.notEqual(request.id,previous.id);
  assert.deepEqual(request.params,previous.params);
  assert.equal(button.disabled,true);
  button.onclick();
  assert.deepEqual(frames,[]);
  await reply(request,{}); await attempt;
};
const staged = deliver.onclick();
const stagedAttempt = frames.shift();
await reply(stagedAttempt,{}); await staged;
assert.match(drafts(card).textContent,/✓ Staged.*confirm in chat/);
assert.match(visibleText(card),/Unread.*✓ Staged/); // A draft receipt is not an acknowledgement.
assert.equal(el('unreadCount').textContent,'1 unread');
await sendAgain(deliver,stagedAttempt);
tick(); await reply(frames.shift(),state('current'));
assert.match(drafts(card).textContent,/Staged/);
const lost = {isError:true,structuredContent:{error_code:'BINDING_REQUIRED',message:'Select a session'}};
await reply(choose('B'),lost);
assert.equal(el('sessions').disabled,true);
assert.equal(el('sessions').children.length,1);
assert.equal(el('sessions').value,'');
assert.equal(el('copyNode').disabled,true);
assert.match(el('summary').textContent,/binding lost.*cito_listen/i);
assert.equal(el('empty').hidden,true);
tick(); assert.deepEqual(frames,[]);
status('A'); await reply(frames.shift(),state('current'));
assert.match(drafts(el('signals').children[0]).textContent,/Staged/);
bind(lost);
assert.equal(el('sessions').children.length,1);
assert.equal(el('signals').children.length,0);
status('A'); await reply(frames.shift(),state('current'));

const singleton = node => bind({structuredContent:{ok:true,...node}});

for (const selectSession of [choose, session => {
  singleton(nodes.find(node => node.session === session));
  return frames.shift();
}]) {
  status('A'); await reply(frames.shift(),state('current'));
  for (const [receipt,label] of [[{},'Prepare Draft Again'],[{isError:true},'Try preparing again'],
    [undefined,'I checked chat — try again']]) {
    const [a] = el('signals').children;
    const interrupted = draftButton(a).onclick();
    const attempt = frames.shift();
    assert.equal(attempt.method,'ui/message');
    assert.match(drafts(a).textContent,/Preparing draft/);
    const pollB = selectSession('B');
    assert.equal(pollB.params.arguments.session,'B');
    assert.ok([...pollB.params.arguments.watched_signal_ids].every(ref => ref === 'other'));
    await reply(pollB,state('other'));
    const [b] = el('signals').children;
    assert.deepEqual(el('signals').children.map(message),['other']);
    assert.equal(draftButton(b).disabled,true);
    draftButton(a).onclick(); draftButton(b).onclick();
    assert.deepEqual(frames,[]); // No duplicate draft or implicit acknowledgement.
    await reply(attempt,receipt); await interrupted; // Settle while B is on screen.
    assert.match(visibleText(b),/Unread/);
    assert.equal(drafts(b).hidden,true);
    assert.equal(draftButton(b).disabled,false);

    const pollA = selectSession('A');
    assert.equal(pollA.params.arguments.session,'A');
    assert.deepEqual([...pollA.params.arguments.watched_signal_ids],['current']);
    await reply(pollA,state('current'));
    assert.deepEqual(el('signals').children,[a]);
    assert.equal(draftButton(a).textContent,label);
    assert.equal(draftButton(a).disabled,false);
    assert.deepEqual(frames,[]);
  }
}
status('A'); await reply(frames.shift(),state('current')); // Restore the picker for clipboard tests.

for (const complete of [() => resolveCopy(), () => rejectCopy(Error('Clipboard unavailable'))]) {
  const disclosure = details(el('signals').children[0]);
  disclosure.open = true;
  const copy = child(disclosure,'button').onclick();
  await reply(choose('B'),state('other'));
  const notice = el('notice').textContent;
  complete(); await copy;
  assert.equal(el('notice').textContent,notice);
  assert.equal(el('manual').hidden,true);
  assert.equal(el('copyText').value,'');
  assert.notEqual(activeElement,el('copyText'));
  await reply(choose('A'),state('current'));
}

const copyCard = el('signals').children[0];
const [,copyWake] = actions(copyCard);
const disclosure = details(copyCard);
disclosure.open = true;
assert.match(visibleText(copyCard),/sig_current.*sender_fixture/);
const copyMessage = child(disclosure,'button');
const denied = copyWake.onclick();
rejectCopy(Error('Clipboard unavailable')); await denied;
assert.equal(el('manual').hidden,false);
assert.equal(el('copyText').value,'Wake: current');
assert.equal(el('copyText').selection,el('copyText').value);
assert.equal(el('copyLabel').textContent,'Copy prompt from Alice');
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
  assert.equal(el('copyLabel').textContent,'Copy message from Alice');
  assert.equal(activeElement,el('copyText'));
  copyMessage.focus();
  settleOlder(); await older;
  assert.equal(el('copyText').value,'current');
  assert.equal(el('notice').textContent,'Use your system copy command.');
  assert.equal(activeElement,copyMessage);
}

await reply(choose('B'),state('other'));
const oldCard = el('signals').children[0];
const retired = draftButton(oldCard).onclick();
const retiredAttempt = frames.shift();
singleton({...nodes[1],binding_generation:2});
await reply(frames.shift(),state('other'));
const freshCard = el('signals').children[0];
assert.notEqual(freshCard,oldCard);
assert.equal(draftButton(freshCard).disabled,true);
await reply(retiredAttempt,{}); await retired;
assert.match(visibleText(freshCard),/Unread/);
assert.equal(drafts(freshCard).hidden,true);
assert.equal(draftButton(freshCard).disabled,false);

const newB = {...nodes[1],binding_generation:2};
bind({structuredContent:{ok:true,session:'B',nodes:[newB]}});
await reply(frames.shift(),state('other'));
assert.deepEqual(el('signals').children,[freshCard]);
singleton(nodes[0]);
const reintroduced = frames.shift();
assert.deepEqual([...reintroduced.params.arguments.watched_signal_ids],[]); // Status removed A.
await reply(reintroduced,state('current'));
assert.match(visibleText(el('signals').children[0]),/Unread/);
assert.equal(drafts(el('signals').children[0]).hidden,true);

// A fresh session can be verified empty or have no renderable unread signals.
const clean = {session:'clean',listener_id:'clean',binding_generation:1};
singleton(clean);
const withoutCards = (count,skipped) => ({structuredContent:{...state('unused').structuredContent,
  unread_signals:[],total_unread_count:count,oversized_skipped:skipped}});
await reply(frames.shift(),withoutCards(0,0));
assert.equal(el('summary').textContent,'● Connected');
assert.equal(el('empty').hidden,false);
assert.equal(el('unreadCount').hidden,true);
assert.equal(el('oversized').hidden,true);
tick(); await reply(frames.shift(),withoutCards(1,1));
assert.equal(el('signals').children.length,0);
assert.equal(el('empty').hidden,true);
assert.equal(el('oversized').hidden,false);
assert.match(el('oversized').textContent,/1 signal is too large.*Ask your chat/);
assert.equal(el('unreadCount').textContent,'1 unread');
tick(); await reply(frames.shift(),withoutCards(0,0));
assert.equal(el('oversized').hidden,true);
assert.equal(el('empty').hidden,false);
status('A'); await reply(frames.shift(),state('current'));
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
  const listen = (about = 'Review requests') => tool('cito_listen',{session:'inbox',scope:'workspace',about});
  const initial = await listen();
  const address = initial.structuredContent.display_address;
  assert.ok(address && address !== initial.structuredContent.scoped_id);
  const sent = [];
  for (const message of ['expired','active','acknowledged']) {
    const result = await tool('cito_send',{to:address,message},otherUrl);
    sent.push(result.structuredContent.signal_id);
  }
  const poll = async endpoint => {
    const frame = frames.shift(); assert.equal(frame.params.name,'cito_poll');
    const result = await rpc(frame,endpoint); await reply(frame,result); return result.structuredContent;
  };
  bind(initial);
  assert.equal(el('signals').children.length,0); // Different listener.
  assert.equal((await poll()).total_unread_count,3);
  assert.equal(el('address').textContent,address);
  assert.equal((await tool('cito_status',{})).structuredContent.nodes[0].display_address,address);
  const cards = [...el('signals').children];
  assert.deepEqual(cards.map(message),['expired','active','acknowledged']);
  const button = draftButton;
  const prepare = button(cards[1]).onclick();
  const draft = frames.shift();
  assert.equal(draft.method,'ui/message');
  await reply(draft,{}); await prepare;
  assert.equal((await tool('cito_inbox',{session:'inbox',ack_all:false})).structuredContent.signals.length,3);
  const {DatabaseSync} = await import('node:sqlite');
  const expireSoon = db => {
    const until = Date.now()+60_000;
    assert.equal(db.prepare(`UPDATE hub_kv SET value=json_set(CAST(value AS TEXT),
      '$.channels."hub:mcp:pull".lease_until_ms',?) WHERE key=?`).run(BigInt(until),initial.structuredContent.listener_id).changes,1);
    return until;
  };
  const db = new DatabaseSync(dbPath);
  try {
    const until = expireSoon(db);
    tick(); const beforeRenewal = await poll();
    assert.equal(beforeRenewal.lease_until_ms,until,JSON.stringify(beforeRenewal));
    const renewal = frames.shift();
    assert.equal(renewal.params.name,'cito_listen');
    assert.equal(renewal.params._meta['cito/renewLease'],true);
    assert.equal(renewal.params._meta['cito/bindingGeneration'],initial.structuredContent.binding_generation);
    assert.equal(renewal.params._meta['cito/listenerId'],initial.structuredContent.listener_id);
    assert.equal(renewal.params.arguments.about,'Review requests');
    await listen('Revised elsewhere');
    const renewed = await rpc(renewal);
    assert.equal(renewed.structuredContent.ok,true,JSON.stringify(renewed));
    assert.equal(renewed.structuredContent.about,'Revised elsewhere');
    assert.ok(renewed.structuredContent.lease_until_ms > beforeRenewal.lease_until_ms);
    await reply(renewal,renewed);
    assert.deepEqual(frames,[]);
    tick(); assert.equal((await poll(otherUrl)).error_code,'BINDING_REQUIRED');
    assert.ok(cards.every(card => button(card).disabled));
    assert.equal(el('signals').children.length,0);
    assert.equal(el('sessions').disabled,true);
    assert.equal(el('sessions').children.length,1);
    assert.equal(db.prepare('UPDATE hub_signals SET created_ms=0 WHERE signal_id=?').run(sent[0]).changes,1);
  } finally { db.close(); }
  const ack = await tool('cito_inbox',{session:'inbox',ack_ids:[sent[2]]});
  assert.equal(ack.structuredContent.acked_count,1);
  const rebound = await listen();
  assert.equal(rebound.structuredContent.binding_generation,initial.structuredContent.binding_generation);
  bind(rebound);
  const recovered = await poll();
  assert.deepEqual(recovered.unread_signals.map(s => s.signal_id),[sent[1]]);
  assert.deepEqual(el('signals').children,[cards[1]]);
  assert.match(el('notice').textContent,/Signal expired — not confirmed as handled/);
  button(cards[0]).onclick();
  assert.deepEqual(frames,[]);
  tick();
  assert.deepEqual([...frames[0].params.arguments.watched_signal_ids],[recovered.unread_signals[0].signal_ref]);
  await poll();
  assert.match(drafts(cards[1]).textContent,/Staged/);
  await sendAgain(button(cards[1]),draft);

  const expiry = new DatabaseSync(dbPath);
  try { expireSoon(expiry); } finally { expiry.close(); }
  tick(); await poll();
  const staleRenewal = frames.shift();
  assert.equal(staleRenewal.params.name,'cito_listen');
  await tool('cito_unlisten',{session:'inbox'});
  const replacement = await listen();
  assert.notEqual(replacement.structuredContent.binding_generation,initial.structuredContent.binding_generation);
  const rejected = await rpc(staleRenewal);
  assert.equal(rejected.structuredContent.error_code,'BINDING_REQUIRED');
  await reply(staleRenewal,rejected);
  assert.equal(el('sessions').disabled,true);
  bind(replacement);
  assert.equal(el('signals').children.length,0); // Same listener, new generation.
  await poll();

  const localDefault = await tool('cito_listen',{session:'default',scope:'workspace',about:'Local listener'});
  const otherDefault = await tool('cito_listen',{session:'default',scope:'workspace',about:'Other listener'},otherUrl);
  const localNode = localDefault.structuredContent, otherNode = otherDefault.structuredContent;
  assert.equal(localNode.binding_generation,otherNode.binding_generation);
  assert.notEqual(localNode.listener_id,otherNode.listener_id);
  await tool('cito_send',{session:'default',to:localNode.display_address,message:'Local deck'},otherUrl);
  await tool('cito_send',{session:'default',to:otherNode.display_address,message:'Other deck'});
  bind(localDefault); await poll();
  assert.equal(message(el('signals').children[0]),'Local deck');
  const oldButton = button(el('signals').children[0]);
  tick();
  const switched = frames[0];
  const crossPrincipal = await poll(otherUrl);
  assert.equal(crossPrincipal.error_code,'BINDING_REQUIRED');
  assert.equal(crossPrincipal.unread_signals,undefined);
  assert.equal(el('address').textContent,'');
  assert.equal(el('signals').children.length,0);
  oldButton.onclick(); assert.deepEqual(frames,[]);
  const deniedRenewal = await rpc({...switched,params:{name:'cito_listen',
    arguments:{session:'default',about:'Stale description'},
    _meta:{...switched.params._meta,'cito/renewLease':true}}},otherUrl);
  assert.equal(deniedRenewal.structuredContent.error_code,'BINDING_REQUIRED');
  bind(otherDefault); await poll(otherUrl);
  assert.equal(el('address').textContent,otherNode.display_address);
  assert.deepEqual(el('signals').children.map(message),['Other deck']);
}
tick(); const last = frames.shift();
emit({id:90,method:'ui/resource-teardown'});
await reply(last,state('late'));
assert.equal(el('signals').children.length,0);
assert.equal(frames.shift().id,90);
boot();
await reply(frames.shift(), {hostCapabilities:{}});
assert.equal(frames.shift().method,'ui/notifications/initialized');
status('A'); await reply(frames.shift(),state('no host draft capability'));
const [unsupported,copyInstead] = actions(el('signals').children[0]);
assert.equal(unsupported.hidden,true);
assert.equal(copyInstead.className,'primary');
assert.equal(copyInstead.textContent,'Copy Prompt');
unsupported.onclick(); assert.deepEqual(frames,[]);
assert.equal(el('notice').hidden,true);
const manualCopy = copyInstead.onclick();
rejectCopy(Error('Clipboard unavailable')); await manualCopy;
assert.equal(el('copyText').value,'Wake: no host draft capability');
emit({id:92,method:'ui/resource-teardown'});
assert.equal(frames.shift().id,92);
assert.equal(el('copyText').value,'');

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
