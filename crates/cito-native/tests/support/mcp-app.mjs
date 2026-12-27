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
assert.doesNotMatch(script,/\b(?:cssText|innerHTML)\b/);
assert.doesNotMatch(markup,/<h1\b|<(?:img|link|iframe)\b|@import/i);
assert.ok([...markup.matchAll(/\bid="([^"]+)"/g)].every(([,id]) => /^\w+$/.test(id)));
assert.doesNotMatch(html,/Prompt Guard: Protected \(Fenced\)/);
assert.match(markup,/<textarea\b[^>]*id="copyText"[^>]*\breadonly\b/);
assert.match(markup,/<details[^>]*id="inboxDetails"[^>]*><summary>Details<\/summary>/);
assert.match(markup,/summary::before\s*\{\s*content:'▸'/);
assert.match(markup,/@media \(max-width:440px\)\s*\{\s*\.address-row \{ flex-basis:100%/);
assert.match(markup,/Copy manually \(⌘C \/ Ctrl\+C\).*Read-only.*id="copyText"/);
assert.match(markup,/id="hint" hidden>Run cito_listen in chat</);
assert.match(markup,/#addressHead[^\n]*text-overflow:ellipsis/);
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
  children = []; text = ''; disabled = false; open = false;
  constructor(tag) { this.tag = tag; }
  get textContent() { return this.text + this.children.map(child => child.textContent).join(''); }
  get selectedOptions() { return this.children.filter(child => child.value === this.value); }
  set textContent(text) { this.text = text; this.children = []; }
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
el('address').append(el('addressHead')); el('address').append(el('addressTail'));
class Option extends Element {
  constructor(text,value) { super('option'); this.textContent = text; this.value = value; }
}
const child = (node,tag) => node.children.find(n => n.tag === tag);
const drafts = node => node.children.find(n => n.className === 'signal-meta').children.find(n => n.role === 'status');
const actionRow = node => node.children.find(n => n.className === 'actions');
const actions = node => actionRow(node).children.filter(n => n.tag === 'button');
const draftButton = node => actions(node)[0];
const message = node => child(node,'pre').textContent;
const details = node => child(actionRow(node),'details');
function visibleText(node) {
  if (node.hidden) return '';
  const children = node.tag === 'details' && !node.open ? [child(node,'summary')] : node.children;
  return [node.text,...children.map(visibleText)].join(' ');
}
const frames = [];
let receive, tick, resolveCopy, rejectCopy, copiedText, requestTimeout;
const styles = new Map();
const documentElement = {style:{setProperty: (key,value) => styles.set(key,value), removeProperty: key => styles.delete(key)}};
const waitForHost = () => new Promise(setImmediate);
const hostOrigin = 'https://host.example.com';
let expectedTarget;
const parent = {postMessage(frame, target) {
  assert.equal(target, expectedTarget, frame.method ?? `reply ${frame.id}`);
  frames.push(frame);
}};
const boot = ({root = documentElement} = {}) => {
  expectedTarget = '*'; styles.clear();
  return vm.runInNewContext(script, {
  window:{parent, addEventListener:(_,cb) => {receive = cb;}},
  document:{documentElement:root,getElementById:el,createElement:tag => new Element(tag)}, Option,
  navigator:{clipboard:{writeText:text => new Promise((resolve,reject) => {copiedText = text; resolveCopy = resolve; rejectCopy = reject;})}},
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
await reply(init, {hostCapabilities:{message:{}},hostContext:{theme:'dark',styles:{variables:{
  '--color-background-primary':' #111 ', '--color-text-primary':'rgb(245, 245, 245)',
  '--font-sans':'"Example Sans", system-ui', '--position':'fixed', '--font-md-size':'200px',
  '--color-border-primary':'rgb(256,0,0)', '--color-ring-primary':'transparent',
  '--color-background-secondary':'url(https://example.com)', '--color-text-secondary':'var(--white)',
  '--font-mono':'<script>'
},css:{fonts:'@import "https://example.com";'}}}});
assert.equal(frames.shift().method,'ui/notifications/initialized');
assert.deepEqual(Object.fromEntries(styles),{'color-scheme':'dark','--color-background-primary':'#111',
  '--color-text-primary':'rgb(245, 245, 245)','--font-sans':'"Example Sans", system-ui'});
const changeTheme = (params,envelope) => emit({method:'ui/notifications/host-context-changed',params},envelope);
changeTheme({theme:'light'},{origin:foreign}); assert.equal(styles.get('color-scheme'),'dark');
changeTheme({theme:'light',styles:{variables:{'--font-mono':"'Example Mono', monospace",'--color-ring-primary':'#abc'}}});
assert.equal(styles.get('color-scheme'),'light');
assert.equal(styles.get('--font-sans'),'"Example Sans", system-ui');
assert.equal(styles.get('--font-mono'),"'Example Mono', monospace");
assert.equal(styles.get('--color-ring-primary'),'#abc');
for (const value of ['#fff; color: red','{color: red}','<red>','vAr (--x)','uRl (anything)', '#ffffff00', 25]) {
  changeTheme({styles:{variables:{'--color-ring-primary':value,'--font-mono':value}}});
  assert.equal(styles.has('--color-ring-primary'),false);
  assert.equal(styles.has('--font-mono'),false);
}
function checkUnbound() {
  assert.equal(el('listener').textContent,'No active listener');
  assert.equal(el('hint').hidden,false);
  assert.equal(el('hub').hidden,true);
  assert.equal(el('dot').className,'');
  assert.equal(el('interrupted').hidden,true);
}
checkUnbound();
for (const id of ['sessions','addressRow','inboxDetails']) assert.equal(el(id).hidden,true,id);
assert.equal(el('signals').hidden,true);
const nodes = ['A','B'].map(session => ({session,listener_id:session,binding_generation:1,
  title:'Review '+session,hub:'work',scoped_id:'work:c_'+session,display_address:'work:alice/mcp#'+session}));
const bind = params => emit({method:'ui/notifications/tool-result',params});
const singleton = node => bind({structuredContent:{ok:true,...node}});
const status = session => bind({structuredContent:{ok:true,nodes,session}});
bind({structuredContent:{ok:true,nodes:[]}});
assert.equal(el('listener').hidden,false);
assert.equal(el('sessions').hidden,true);
assert.equal(el('copyNode').disabled,true);
const english = 'Review deployment readiness and release communications '.repeat(3).trim();
const cjk = '製品リリースに向けた進行状況と運用計画の確認'.repeat(5);
const conversations = [english,english,english.toLowerCase(),cjk,''].map((title,i) => ({...nodes[0],
  title, session:'conv:'+String(i+1).repeat(32), listener_id:String(i+1).repeat(64)}));
conversations[4].title = conversations[4].session;
for (const shared of [4,31]) {
  const colliding = conversations.slice(0,2).map((node,i) => ({...node,
    session:'conv:'+String(i+1).repeat(32-shared)+'abcd'.repeat(8).slice(-shared)}));
  bind({structuredContent:{ok:true,nodes:colliding}});
  const options = el('sessions').children.slice(1);
  assert.notEqual(options[0].textContent,options[1].textContent);
  for (const [i,option] of options.entries()) {
    assert.equal(option.value,colliding[i].session);
    assert.ok(option.textContent.endsWith(colliding[i].session.slice(-shared-1)));
  }
}
const raw = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaa1111';
const ordinaryTitle = 'iconv: UTF-8 migration';
const guideTitle = 'conv:guide';
const titleWithId = 'Review (CONV:'+raw.toUpperCase()+')';
const collisionTitles = ['Review','Review CONV:'+raw.toUpperCase(),'Release Desk',' Release  Desk ',
  ordinaryTitle,'Select a session', ...[4,8,16,32].map(width => 'Review · #'+raw.slice(-width)),
  ' Review  ·  #'+raw+'  ·  (2) ',guideTitle];
const collisions = collisionTitles.map((title,i) => ({...nodes[0],title,
  session:'conv:'+(i ? i.toString(16).repeat(32) : raw), listener_id:'c_'+i.toString(16).repeat(16)}));
const conversationId = /\bconv:[\da-f]{32}\b/i;
const emptyInbox = {structuredContent:{acked_signal_ids:[],expired_signal_ids:[],unread_signals:[]}};
for (const [title,expected] of [[ordinaryTitle,ordinaryTitle],[guideTitle,guideTitle],[titleWithId,'Review ( )']]) {
  singleton({...nodes[0],title});
  assert.equal(el('listener').hidden,false);
  assert.equal(el('listener').textContent,expected);
  assert.equal(el('hub').textContent,'· work');
  assert.equal(el('hint').hidden,true);
  assert.equal(el('sessions').hidden,true);
  await reply(frames.shift(),emptyInbox);
}
// Literal successors occupy every suffix width, then reserve the first ordinal.
for (const order of [collisions,collisions.toReversed()]) {
  bind({structuredContent:{ok:true,nodes:order}});
  const options = el('sessions').children;
  assert.equal(new Set(options.map(o=>o.textContent.trim().replace(/[\t\n\f\r ]+/g,' '))).size,order.length+1);
  assert.deepEqual(options.slice(1).map(o=>o.value),order.map(n=>n.session));
  const labels = new Map(options.map(o=>[o.value,o.textContent]));
  assert.ok(options.every(o => !conversationId.test(o.textContent)));
  assert.equal(labels.get(collisions[0].session),'Review · #'+raw+' · (3)');
  assert.equal(labels.get(collisions[1].session),'Review · #11111111');
  assert.equal(labels.get(collisions[2].session),'Release Desk · #2222');
  assert.equal(labels.get(collisions[3].session),'Release Desk · #3333');
  assert.equal(labels.get(collisions[4].session),ordinaryTitle);
  assert.equal(labels.get(collisions[5].session),'Select a session · #5555');
  for (const node of collisions.slice(6)) {
    assert.equal(labels.get(node.session),node.title.trim().replace(/ +/g,' '));
  }
  for (const node of order) {
    el('sessions').value = node.session; el('sessions').onchange();
    const poll = frames.shift();
    assert.equal(poll.params.name,'cito_poll');
    assert.equal(poll.params.arguments.session,node.session);
    assert.equal(poll.params._meta['cito/listenerId'],node.listener_id);
    assert.equal(poll.params._meta['cito/bindingGeneration'],node.binding_generation);
    assert.equal(el('selectedSession').textContent,labels.get(node.session));
    assert.equal(el('selectedSession').hidden,false);
    assert.doesNotMatch(el('selectedSession').textContent,conversationId);
    await reply(poll,emptyInbox);
  }
}
bind({structuredContent:{ok:true,nodes:conversations}});
assert.deepEqual(el('sessions').children.map(option => option.textContent),
  ['Select a session',english+' · #1111',english+' · #2222',english.toLowerCase(),cjk,'Listener']);
assert.equal(el('sessions').children[1].value,conversations[0].session);
assert.equal(el('sessions').hidden,false);
assert.equal(el('listener').hidden,true);
assert.equal(el('sessionCount').textContent,'· 5 sessions');
assert.equal(el('inboxDetails').open,false);
assert.equal(el('selectedSession').hidden,true);
assert.deepEqual(frames,[]);
el('sessions').value = conversations[1].session; el('sessions').onchange();
assert.equal(el('selectedSession').textContent,english+' · #2222');
assert.equal(el('selectedSession').hidden,false);
const titlePoll = frames.shift();
status('A');
assert.equal(el('summary').textContent,'Checking inbox…');
assert.equal(el('dot').className,'checking');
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
await reply(titlePoll,state('stale title test'));
const [card] = el('signals').children;
assert.equal(el('signals').children.length,1);
assert.equal(card.children.find(c => c.textContent === 'current')?.textContent,'current');
const deliver = draftButton(card);
assert.equal(el('address').textContent,nodes[0].display_address);
assert.equal(el('summary').textContent,'Connected');
assert.equal(el('dot').className,'online');
assert.equal(el('hub').textContent,'· work');
assert.equal(el('unreadCount').textContent,'1 unread');
assert.equal(el('unreadCount').className,'pill unread');
assert.equal(el('protected').hidden,false);
assert.equal(el('inboxDetails').open,false);
assert.equal(el('sessionCount').textContent,'· 2 sessions');
assert.equal(el('unreadCount').hidden,false);
assert.match(visibleText(card),/← Alice.*Unread/);
assert.doesNotMatch(visibleText(card),/Protected|sender_fixture|sig_|Received:|Copy Message/);
assert.equal(child(details(card),'summary').textContent,'Info');
assert.equal(child(details(card),'button').textContent,'Copy Message');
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
assert.equal(el('summary').textContent,'△ Hub unavailable');
assert.equal(el('dot').className,'offline');
assert.equal(el('retry').hidden,false);
assert.equal(el('interrupted').hidden,false);
assert.equal(el('signals').children.length,0);
for (const id of ['signals','addressRow','protected','unreadCount','oversized']) assert.equal(el(id).hidden,true,id);
assert.equal(el('copyNode').disabled,true);
assert.ok([...actions(card),child(details(card),'button')].every(b => b.disabled));
tick(); await reply(frames.shift(),state('current'));
assert.equal(deliver.disabled,false);
assert.equal(el('interrupted').hidden,true);
assert.equal(el('retry').hidden,true);
assert.equal(el('dot').className,'online');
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
assert.equal(drafts(card).textContent,'✓ Draft staged · Still unread');
assert.match(visibleText(card),/✓ Draft staged · Still unread/);
assert.equal(el('unreadCount').textContent,'1 unread'); // A draft receipt is not an acknowledgement.
assert.equal(el('stagedCount').textContent,'✓ 1 staged');
await sendAgain(deliver,stagedAttempt);
tick(); await reply(frames.shift(),state('current'));
assert.match(drafts(card).textContent,/Draft staged/);
const lost = {isError:true,structuredContent:{error_code:'BINDING_REQUIRED',message:'Select a session'}};
await reply(choose('B'),lost);
assert.equal(el('sessions').disabled,true);
assert.equal(el('sessions').children.length,1);
assert.equal(el('sessions').value,'');
assert.equal(el('copyNode').disabled,true);
assert.equal(el('summary').textContent,'Inbox disconnected.');
checkUnbound();
for (const id of ['sessions','addressRow','inboxDetails','unreadCount','stagedCount','signals']) {
  assert.equal(el(id).hidden,true,id);
}
tick(); assert.deepEqual(frames,[]);
status('A'); await reply(frames.shift(),state('current'));
assert.match(drafts(el('signals').children[0]).textContent,/Draft staged/);
bind(lost);
assert.equal(el('summary').textContent,'Inbox disconnected.');
checkUnbound();
assert.equal(el('sessions').children.length,1);
assert.equal(el('signals').children.length,0);
status('A'); await reply(frames.shift(),state('current'));

const longAddress = 'work:alice/mcp#'+('release-readiness-check-'.repeat(8))+'9abe';
const only = {...conversations[3],display_address:longAddress};
singleton(only);
assert.equal(el('listener').textContent,cjk);
assert.equal(el('hub').textContent,'· work');
assert.equal(el('listener').hidden,false);
assert.equal(el('sessions').hidden,true);
assert.equal(el('addressRow').hidden,true); // Wait for the binding to be verified.
await reply(frames.shift(),state('single'));
assert.equal(el('addressRow').hidden,false);
assert.equal(el('address').textContent,longAddress);
assert.equal(el('addressTail').textContent,longAddress.slice(-9));
assert.equal(el('sessionCount').textContent,'');
assert.equal(el('singleSession').hidden,false);
const deniedAddress = el('copyNode').onclick();
rejectCopy(Error('Clipboard unavailable')); await deniedAddress;
assert.equal(el('copyLabel').textContent,'Copy listener address');
assert.equal(el('copyText').selection,longAddress);
assert.equal(activeElement,el('copyText'));
el('copyNode').focus();
assert.equal(el('copyNode').textContent,'Copy');
const copyAddress = el('copyNode').onclick();
assert.equal(copiedText,longAddress);
resolveCopy(); await copyAddress;
assert.equal(el('copyNode').textContent,'✓ Copied');
assert.equal(el('manual').hidden,true);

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
assert.match(visibleText(copyCard),/sig_current.*sender_fixture.*Received:.*Copy Message/);
const receivedTime = child(disclosure.children.find(node => node.text.startsWith('Received:')),'time');
assert.equal(receivedTime.textContent,new Date(receivedTime.dateTime).toLocaleString());
const copyMessage = child(disclosure,'button');
const denied = copyWake.onclick();
rejectCopy(Error('Clipboard unavailable')); await denied;
assert.equal(el('manual').hidden,false);
assert.equal(el('copyText').value,'Wake: current');
assert.equal(el('copyText').selection,el('copyText').value);
assert.equal(el('copyLabel').textContent,'Copy prompt from Alice');
assert.equal(el('notice').hidden,true);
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
  assert.equal(el('notice').hidden,true);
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
assert.equal(el('summary').textContent+el('unreadCount').textContent,'Connected · 0 unread');
assert.equal(el('unreadCount').className,'');
assert.equal(el('unreadCount').hidden,false);
assert.equal(el('oversized').hidden,true);
tick(); await reply(frames.shift(),withoutCards(1,1));
assert.equal(el('signals').children.length,0);
assert.equal(el('oversized').hidden,false);
assert.match(el('oversized').textContent,/1 oversized signal omitted.*cito_inbox/);
assert.equal(el('unreadCount').textContent,'1 unread');
tick(); await reply(frames.shift(),withoutCards(0,0));
assert.equal(el('oversized').hidden,true);
assert.equal(el('unreadCount').textContent,' · 0 unread');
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
  assert.match(drafts(cards[1]).textContent,/Draft staged/);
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

// The browser requires '*' as the outbound target of an opaque parent, but
// its inbound serialization is pinned to 'null', not a wildcard.
boot({root:null});
const opaque = {origin:'null'};
emit({id:frames.shift().id,result:{hostCapabilities:{},hostContext:{theme:'dark'}}},opaque);
await waitForHost();
assert.equal(frames.shift().method,'ui/notifications/initialized');
const bindOpaque = {method:'ui/notifications/tool-result',params:{structuredContent:{ok:true,nodes,session:'A'}}};
emit(bindOpaque);
emit(bindOpaque,{...opaque,source:{}});
assert.deepEqual(frames,[]);
emit(bindOpaque,opaque);
const opaquePoll = frames.shift();
emit({id:opaquePoll.id,result:state('wrong origin')});
await waitForHost();
assert.equal(el('signals').hidden,true);
emit({id:opaquePoll.id,result:state('opaque parent')},opaque);
await waitForHost();
assert.equal(message(el('signals').children[0]),'opaque parent');
emit({id:93,method:'ui/resource-teardown'});
assert.deepEqual(frames,[]);
emit({id:94,method:'ui/resource-teardown'},opaque);
assert.equal(frames.shift().id,94);
assert.equal(tick,null);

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
