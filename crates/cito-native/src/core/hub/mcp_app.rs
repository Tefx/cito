//! Listener resource for MCP Apps. Only the parent host transports JSON-RPC;
//! the iframe has neither network access nor Hub credentials.
use crate::core::{
    config::HubTrust,
    identity::{format_signal_reference, string},
    mcp_protocol::{format_wake_payload, LISTENER_RESOURCE_URI},
};
use serde_json::{json, Value};

pub(super) fn resource(read: bool) -> Value {
    let mut resource = json!({"uri":LISTENER_RESOURCE_URI,"mimeType":"text/html;profile=mcp-app"});
    if read {
        resource["text"] = json!(HTML);
        resource["_meta"]["ui"]["csp"] = json!({"connectDomains":[],"resourceDomains":[]});
    } else {
        resource["name"] = json!("Listener inbox");
    }
    resource
}

pub(super) fn signal(hub: &str, session: &str, row: &Value, data: &Value) -> Value {
    let id = string(row, "signal_id");
    let reference = format!("signal/{hub}:{id}");
    // Source fields are sender-controlled too: keep them inside the adaptive fence.
    let source = format!(
        "Hub: {hub}\nSession: {session}\nSignal: {reference}\nFrom: {}\n\n{}",
        data["from"],
        string(data, "message")
    );
    let fenced = format_wake_payload(HubTrust::Untrusted, &source);
    let prompt = format!("Incoming listener signal:\n{fenced}\n\nUse the session above. Read truncated bodies with cito_inbox(ack_all: false). After handling, acknowledge the signal reference with cito_inbox(ack_ids: [...]).");
    json!({"signal_id":format_signal_reference(hub,id,false), "signal_ref":reference, "watch_id":format!("signal/local:{id}"), "seq":row["seq"],
        "from":data["from"], "trust":"untrusted", "created_at_ms":row["created_ms"], "message":data["message"], "wake_prompt":prompt})
}

const HTML: &str = r##"<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'">
<title>Listener inbox</title><style>
:root {
  color-scheme:light dark;
  --canvas:light-dark(#FAF9F6,#171615); --card:light-dark(#FFFFFF,#201F1D); --inset:light-dark(#F2EFEA,#292724);
  --text:light-dark(#24211E,#F5F0E9); --muted:light-dark(#57514B,#BDB5AB);
  --hairline:light-dark(#DDD6CF,#3C3833); --control:light-dark(#81786E,#978C7F);
  --focus:light-dark(#1D4ED8,#AFC7FF); --primary:light-dark(#2563EB,#2563EB); --on-primary:light-dark(#FFFFFF,#FFFFFF);
  --unread:light-dark(#1D4ED8,#B7CAFF); --unread-bg:light-dark(#EBF1FF,#293653);
  --green:light-dark(#166534,#B2E0BC); --staged-bg:light-dark(#E8F4EA,#273E30);
  --warn:light-dark(#85400C,#F4C389);
}
* { box-sizing:border-box; }
html { background:var(--canvas); color:var(--text); font:1rem/1.5 system-ui,sans-serif; overflow-wrap:anywhere; font-variant-numeric:tabular-nums; }
body { margin:0; padding:1rem; }
main { max-width:42rem; margin:auto; }
header,.address-row,.status,.signal-meta,.actions { display:flex; flex-wrap:wrap; align-items:center; gap:.5rem; min-width:0; }
header { justify-content:space-between; margin-bottom:.75rem; }
h1,h2,p,pre { margin:0; }
h1 { font-size:1.25rem; font-weight:700; }
h2 { font-size:1rem; line-height:1.35; }
.mark { color:var(--unread); }
.session,article { min-width:0; border:1px solid var(--hairline); border-radius:.75rem; background:var(--card); padding:.75rem; }
.session label { display:block; color:var(--muted); font-size:.8125rem; font-weight:650; }
.address-row { margin-top:.5rem; flex-wrap:nowrap; }
.address-row p { flex:1; min-width:0; font-size:.8125rem; user-select:text; }
.mono { font-family:ui-monospace,monospace; }
.status { margin:.625rem 0; color:var(--muted); font-size:.8125rem; }
.status .online { color:var(--green); font-weight:650; }
.protected { border-left:1px solid var(--hairline); padding-left:.5rem; }
.message { margin:.625rem 0; font-size:.875rem; }
.attention { color:var(--warn); }
#signals { display:grid; gap:.625rem; }
.signal-meta { margin:.25rem 0 .625rem; color:var(--muted); font-size:.8125rem; }
.pill { display:inline-block; padding:.125rem .5rem; border-radius:1rem; font-size:.75rem; font-weight:700; }
.unread { color:var(--unread); background:var(--unread-bg); }
.staged { margin-top:.5rem; color:var(--green); background:var(--staged-bg); }
pre { white-space:pre-wrap; overflow-wrap:anywhere; font:inherit; font-size:.9375rem; padding:.625rem .75rem; border-radius:.375rem; background:var(--inset); }
.actions { margin-top:.75rem; }
button,select,textarea { font:inherit; font-size:.875rem; min-width:0; max-width:100%; min-height:44px; background:var(--inset); color:var(--text); border:1px solid var(--control); border-radius:.375rem; padding:.375rem .625rem; }
button,summary { cursor:pointer; font-weight:650; }
button { white-space:normal; overflow-wrap:anywhere; }
select { display:block; width:100%; margin-top:.25rem; text-overflow:ellipsis; }
button.primary:not(:disabled) { background:var(--primary); color:var(--on-primary); border-color:var(--primary); }
button:disabled,select:disabled { color:var(--muted); opacity:1; cursor:default; }
:focus-visible { outline:3px solid var(--focus); outline-offset:2px; }
summary { min-height:44px; padding:.6875rem .125rem; color:var(--muted); font-size:.875rem; }
.details { padding-top:.25rem; }
.details p,footer p { margin:0 0 .5rem; font-size:.8125rem; color:var(--muted); }
footer { margin-top:.75rem; border-top:1px solid var(--hairline); }
footer details + details { border-top:1px solid var(--hairline); }
#manual { display:block; margin:.75rem 0; font-size:.875rem; }
textarea { display:block; width:100%; margin-top:.25rem; resize:vertical; overflow-wrap:anywhere; }
[hidden] { display:none !important; }
</style></head><body><main>
<header><h1><span class="mark" aria-hidden="true">◉</span> Listener Inbox</h1><span id="unreadCount" class="pill unread" hidden></span></header>
<section class="session" aria-label="Listener session"><label>Session <select id="sessions" disabled><option>Select a session</option></select></label>
<div id="addressRow" class="address-row" hidden><p id="address" class="mono"></p><button id="copyNode" disabled>Copy</button></div></section>
<div class="status"><span id="summary" role="status">Connecting to host…</span><span id="protected" class="protected" hidden>Protected</span></div>
<p id="notice" class="message" role="status" hidden></p>
<p id="empty" class="message" hidden>No unread signals.</p>
<p id="oversized" class="message attention" hidden></p>
<section id="signals" aria-label="Signals" hidden></section>
<label id="manual" hidden><span id="copyLabel"></span><textarea id="copyText" rows="4" readonly></textarea></label>
<footer>
<details><summary>Session &amp; lease</summary><p>The listener lease renews automatically while this inbox is open and connected.</p><p id="lease">No verified lease.</p></details>
<details><summary>How drafts work</summary><p>Prepare a draft, then review and confirm it in chat. If the host cannot prepare a draft, use Copy Prompt and paste it yourself. Neither action marks the signal read. Ask your chat to acknowledge it after handling it.</p><p>On protected hubs, sender content is quoted in the prompt so chat can distinguish it from instructions.</p></details>
</footer></main>
<script>
'use strict';
const el = id => document.getElementById(id);
let nextId = 0, origin = '*', timer, host = {kind:'starting'}, copySeq = 0, copyItem;
let binding = {kind:'none'}, items = new Map(), draftAttempt;
const pending = new Map(), decks = new Map();
// Keep cards for the current and previous session, plus an outstanding draft.
// Older sessions need only draft receipts, never DOM nodes or message bodies.
function trimDecks() {
  let recent = 0;
  for (const [id,deck] of [...decks].reverse()) {
    if (++recent <= 2 || draftAttempt?.deck === deck) continue;
    for (const [ref,item] of deck.items) {
      if (item.delivery === 'unread') deck.items.delete(ref);
      else if (item.card) deck.items.set(ref,{seq:item.seq,delivery:item.delivery});
    }
    if (!deck.items.size) decks.delete(id);
  }
}
const renewWithinMs = 5 * 60 * 1000;
const relativeTime = new Intl.RelativeTimeFormat('en',{numeric:'auto'});
function post(frame) { window.parent.postMessage({jsonrpc:'2.0', ...frame}, origin); }
function request(method, params) {
  return new Promise((resolve,reject) => {
    const id = ++nextId;
    const timeout = setTimeout(() => { pending.delete(id); reject(new Error('Host did not respond')); }, 15000);
    pending.set(id, frame => {
      clearTimeout(timeout);
      if (frame.error || frame.result?.isError && method !== 'ui/message') {
        reject(Object.assign(new Error('Host request unavailable'), {code:frame.result?.structuredContent?.error_code}));
      } else resolve(frame.result);
    });
    post({id,method,params});
  });
}
function notify(text) { el('notice').textContent = text; el('notice').hidden = !text; }
function status(text, online = false) {
  const summary = el('summary');
  if (summary.textContent !== text) summary.textContent = text;
  summary.className = online ? 'online' : '';
}
function timeSince(ms) {
  const minutes = Math.floor(Math.max(0,Date.now() - ms) / 60000);
  if (minutes === 0) return 'Just now';
  if (minutes < 60) return relativeTime.format(-minutes,'minute');
  if (minutes < 1440) return relativeTime.format(-Math.floor(minutes / 60),'hour');
  return relativeTime.format(-Math.floor(minutes / 1440),'day');
}
function clearCopy() { copySeq++; copyItem = undefined; el('manual').hidden = true; el('copyText').value = ''; el('copyLabel').textContent = ''; }
async function copy(text, label, item) {
  clearCopy();
  copyItem = item;
  const intent = copySeq;
  const current = () => host.kind === 'ready' && intent === copySeq;
  try { await navigator.clipboard.writeText(text); if (current()) { el('manual').hidden = true; el('copyText').value = ''; notify('Copied'); } }
  catch { if (!current()) return; el('copyLabel').textContent = label; el('copyText').value = text; el('manual').hidden = false; el('copyText').focus(); el('copyText').select(); notify('Use your system copy command.'); }
}
function element(tag, text, parent) {
  const child = document.createElement(tag); child.textContent = text; parent.append(child); return child;
}
function button(label, parent, action) { const b = element('button',label,parent); b.onclick = action; return b; }
const deliveryText = {
  pending:'Preparing draft…', staged:'✓ Staged — review and confirm in chat.',
  refused:'The host refused to prepare a draft. Try again or copy the prompt for chat.',
  unknown:'Draft outcome unknown. Check chat before retrying or pasting the prompt.',
};
function updateDelivery(item) {
  if (!item.card) return;
  const text = deliveryText[item.delivery] ?? '';
  if (item.state.textContent !== text) item.state.textContent = text;
  item.state.hidden = !text;
  item.state.className = item.delivery === 'staged' ? 'pill staged' :
    item.delivery === 'pending' ? 'message' : 'message attention';
  item.deliver.textContent = {staged:'Prepare Draft Again',refused:'Try preparing again',unknown:'I checked chat — try again'}[item.delivery] || 'Prepare Draft';
  item.deliver.hidden = !host.canMessage;
  item.deliver.disabled = binding.kind !== 'selected' || binding.connection !== 'online' || !host.canMessage || !!draftAttempt;
  item.copyMessage.disabled = binding.kind !== 'selected' || binding.connection !== 'online';
  item.copyPrompt.disabled = item.copyMessage.disabled || item.delivery === 'pending';
}
function retire(ref) {
  const item = items.get(ref);
  if (!item) return false;
  if (copyItem === item) clearCopy();
  item.card?.remove(); items.delete(ref);
  return true;
}
function showSignal(signal) {
  // The hosted poll always accepts local. The advertised name may change
  // between polls; refresh its prompt without losing this binding's draft.
  const ref = signal.watch_id ?? signal.signal_ref;
  const previous = items.get(ref);
  const time = signal.created_at_ms ? timeSince(signal.created_at_ms) : '';
  if (previous?.card && previous.seq === signal.seq && previous.reference === signal.signal_ref) {
    if (previous.time.textContent !== time) previous.time.textContent = time;
    return;
  }
  if (previous) retire(ref);
  const card = element('article','',el('signals'));
  const sender = signal.from?.title || signal.from?.user;
  element('h2',sender || 'Incoming signal',card);
  const source = sender ? ' from '+sender : '';
  const meta = element('div','',card); meta.className = 'signal-meta';
  element('span','Unread',meta).className = 'pill unread';
  const timestamp = element('time',time,meta); timestamp.hidden = !time;
  element('pre',signal.message,card);
  const state = element('p','',card); state.setAttribute('role','status');
  const actions = element('div','',card); actions.className = 'actions';
  const delivery = previous?.seq === signal.seq ? previous.delivery : 'unread';
  const item = previous?.seq === signal.seq ? previous : {};
  Object.assign(item,{card,state,time:timestamp,seq:signal.seq,delivery,reference:signal.signal_ref}); items.set(ref,item);
  item.deliver = button('',actions,async () => {
    if (items.get(ref) !== item || item.deliver.disabled) return;
    const attemptId = binding.target.listener_id;
    const attempt = draftAttempt = {deck:decks.get(attemptId),item};
    item.delivery = 'pending'; items.forEach(updateDelivery);
    let delivery = 'unknown';
    try {
      const result = await request('ui/message',{role:'user',content:[{type:'text',text:signal.wake_prompt}]});
      if (result?.isError === true) delivery = 'refused';
      else if (result && typeof result === 'object' && !Array.isArray(result) &&
          (result.isError === undefined || result.isError === false)) delivery = 'staged';
    } catch { /* No staging receipt. The host may already have acted. */ }
    if (draftAttempt !== attempt) return;
    draftAttempt = undefined;
    if (decks.get(attemptId) === attempt.deck && attempt.deck.items.get(ref) === attempt.item) attempt.item.delivery = delivery;
    trimDecks();
    items.forEach(updateDelivery);
  });
  item.deliver.className = 'primary';
  item.copyPrompt = button('Copy Prompt',actions,() => { if (items.get(ref) === item && !item.copyPrompt.disabled) return copy(signal.wake_prompt,'Copy prompt'+source,item); });
  item.copyPrompt.className = host.canMessage ? '' : 'primary';
  const details = element('details','',card); details.className = 'details';
  element('summary','Details & Copy Message',details);
  element('p','Signal: '+signal.signal_ref,details).className = 'mono';
  if (signal.from?.listener_id) element('p','Sender ID: '+signal.from.listener_id,details).className = 'mono';
  if (signal.created_at_ms) element('p','Received: '+new Date(signal.created_at_ms).toLocaleString(),details);
  item.copyMessage = button('Copy Message',details,() => { if (items.get(ref) === item && !item.copyMessage.disabled) return copy(signal.message,'Copy message'+source,item); });
}
function pickerOptions(nodes) {
  const picker = el('sessions');
  picker.replaceChildren(new Option('Select a session',''));
  nodes.forEach(n => picker.add(new Option(n.title ? n.title+' — '+n.session : n.session,n.session)));
  picker.disabled = !nodes.length; picker.value = '';
  picker.onchange = nodes.length ? () => select(nodes.find(n => n.session === picker.value)) : null;
}
function showAddress(target) {
  const text = target?.display_address || '';
  const address = el('address');
  if (address.textContent !== text) address.textContent = text;
  el('copyNode').disabled = el('addressRow').hidden = !text;
}
function projectInbox(p, leaseUntil) {
  const count = p?.total_unread_count ?? 0;
  const skipped = p?.oversized_skipped ?? 0;
  el('unreadCount').hidden = !count;
  el('unreadCount').textContent = count ? count+' unread' : '';
  el('protected').hidden = !p || p.route_trust === 'trusted';
  el('lease').textContent = leaseUntil ? 'Lease until: '+new Date(leaseUntil).toLocaleString() : 'No verified lease.';
  el('empty').hidden = !p || !!count || !!items.size || !!skipped;
  el('oversized').hidden = !skipped;
  el('oversized').textContent = !skipped ? '' :
    (skipped === 1 ? '1 signal is too large' : skipped+' signals are too large')+' to show here. Ask your chat to read the inbox.';
}
async function refresh() {
  const current = binding;
  if (host.kind !== 'ready' || current.kind !== 'selected' || current.inFlight) return;
  const {target} = current;
  current.inFlight = true;
  try {
    const watched = [...items.keys()];
    const args = {session:target.session};
    const meta = {'cito/listenerId':target.listener_id ?? null,'cito/bindingGeneration':target.binding_generation ?? null};
    const result = await request('tools/call',{name:'cito_poll',arguments:{...args,watched_signal_ids:watched},_meta:meta});
    if (binding !== current) return;
    const p = result.structuredContent;
    let leaseUntil = p.lease_until_ms;
    if (Number.isSafeInteger(target.binding_generation) && leaseUntil && leaseUntil - p.server_time_ms <= renewWithinMs) {
      // The listen schema requires a description; lease-only requests never write it.
      const renewed = await request('tools/call',{name:'cito_listen',arguments:{...args,about:p.about || 'Listener inbox'},_meta:{...meta,'cito/renewLease':true}});
      if (binding !== current) return;
      leaseUntil = renewed.structuredContent.lease_until_ms;
    }
    current.connection = 'online';
    showAddress(target);
    if (el('signals').hidden) {
      el('signals').replaceChildren(...Array.from(items.values(), item => item.card).filter(Boolean));
      el('signals').hidden = false;
    }
    for (const ref of p.acked_signal_ids) if (retire(ref)) notify('Signal acknowledged');
    for (const ref of p.expired_signal_ids) if (retire(ref)) notify('Signal expired — not confirmed as handled');
    p.unread_signals.forEach(showSignal);
    status('● Connected',true);
    projectInbox(p,leaseUntil);
    items.forEach(updateDelivery);
  } catch (e) {
    if (binding !== current) return;
    if (e.code === 'BINDING_REQUIRED') {
      binding = {kind:'lost',target}; pickerOptions([]);
      status('Listener binding lost. Run cito_listen in chat to reconnect.');
    } else {
      current.connection = 'offline';
      status('Offline · Retrying automatically…');
    }
    notify(''); clearProjection();
    items.forEach(updateDelivery);
  } finally { current.inFlight = false; }
}
function clearProjection() {
  clearCopy(); showAddress(null); projectInbox();
  el('signals').hidden = true;
  el('signals').replaceChildren();
}
function select(target) {
  clearProjection(); notify('');
  let deck = decks.get(target?.listener_id);
  if (target && (!deck || deck.generation !== target.binding_generation)) {
    deck = {generation:target.binding_generation,items:new Map()};
  }
  if (target) {
    decks.delete(target.listener_id);
    decks.set(target.listener_id,deck);
    trimDecks();
  }
  items = deck?.items ?? new Map();
  binding = target ? {kind:'selected',target,connection:'checking'} : {kind:'none'};
  items.forEach(updateDelivery);
  status(target ? 'Checking inbox…' : host.kind === 'closed' ? 'Inbox closed.' :
    'No session selected. Choose a session or run cito_listen in chat to create one.');
  refresh();
}
function bind(result) {
  const payload = result.structuredContent;
  const authoritative = Array.isArray(payload?.nodes);
  const nodes = payload?.ok ? (authoritative ? payload.nodes : [payload]) : [];
  if (authoritative) {
    const generations = new Map(nodes.map(n => [n.listener_id,n.binding_generation]));
    for (const [id,deck] of decks) if (generations.get(id) !== deck.generation) decks.delete(id);
  }
  pickerOptions(nodes);
  const target = nodes.find(n => n.session === payload.session) ?? (nodes.length === 1 ? nodes[0] : null);
  if (target) el('sessions').value = target.session;
  select(target);
  if (!payload?.ok) status('No listener binding. Run cito_listen in chat to reconnect.');
}
el('copyNode').onclick = () => { if (binding.kind === 'selected' && !el('copyNode').disabled) copy(binding.target.display_address,'Copy listener address'); };
function theme(ctx) { if (ctx?.theme === 'light' || ctx?.theme === 'dark') document.documentElement.style.colorScheme = ctx.theme; }
window.addEventListener('message', e => {
  const f = e.data;
  if (e.source !== window.parent || (origin !== '*' && e.origin !== origin) || f?.jsonrpc !== '2.0') return;
  if (!f.method && pending.has(f.id)) {
    if (origin === '*' && e.origin !== 'null') origin = e.origin;
    pending.get(f.id)(f); pending.delete(f.id);
  } else if (host.kind === 'ready' && f.method === 'ui/notifications/tool-result') bind(f.params);
  else if (host.kind === 'ready' && f.method === 'ui/notifications/host-context-changed') theme(f.params);
  else if (f.method === 'ui/resource-teardown') { host = {kind:'closed'}; decks.clear(); pickerOptions([]); select(null); clearInterval(timer); post({id:f.id,result:{}}); }
});
request('ui/initialize',{appInfo:{name:'Listener inbox',version:'1.0.0'},appCapabilities:{},protocolVersion:'2026-01-26'}).then(result => {
  if (host.kind === 'closed') return;
  host = {kind:'ready',canMessage:!!result.hostCapabilities?.message}; theme(result.hostContext);
  status('No session yet. Run cito_listen in chat to connect.');
  post({method:'ui/notifications/initialized',params:{}}); timer = setInterval(refresh,5000);
}).catch(() => { if (host.kind !== 'closed') status('Could not connect to the host. Reopen Listener Inbox to try again.'); });
</script></body></html>"##;
