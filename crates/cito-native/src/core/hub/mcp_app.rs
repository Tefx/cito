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
:root { color-scheme:light dark; --bg:light-dark(#ffffff,#171b22); --panel:light-dark(#f2f4f8,#252c37); --text:light-dark(#192331,#f5f7fb); --muted:light-dark(#405267,#c9d4e2); --accent:light-dark(#144d76,#a5d8ff); --warn:light-dark(#793900,#ffcf94); }
* { box-sizing:border-box; }
html { height:100%; overflow:auto; background:var(--bg); color:var(--text); font:1rem/1.45 system-ui,sans-serif; overflow-wrap:anywhere; }
body { margin:0; padding:min(4vw,1rem); }
h1 { margin:0; font-size:1.35rem; } h2 { font-size:1.05rem; margin:0 0 .4rem; }
header { padding-bottom:1rem; } label { display:block; margin:.6rem 0; }
article { padding:1rem 0; border-top:1px solid var(--muted); }
p { margin:.5rem 0; } pre { white-space:pre-wrap; font:inherit; padding:.75rem; background:var(--panel); }
.actions { display:flex; flex-wrap:wrap; gap:.4rem; } button,select,textarea { font:inherit; min-width:0; max-width:100%; background:var(--bg); color:var(--accent); border:1px solid currentColor; border-radius:.35rem; padding:.35em .55em; }
button { cursor:pointer; white-space:normal; overflow-wrap:anywhere; } button:disabled { color:var(--muted); cursor:default; }
:focus-visible { outline:3px solid var(--accent); outline-offset:2px; }
small,#summary { color:var(--muted); } .badge { font-weight:600; color:var(--warn); }
textarea { display:block; width:100%; } [hidden] { display:none !important; }
</style></head><body><main>
<header><h1>Listener inbox</h1><label>Session <select id="sessions" disabled><option>Select a session</option></select></label>
<p id="address"></p><div class="actions"><button id="copyNode" disabled>Copy node address</button></div>
<p id="summary">Connecting to host…</p><p id="notice" role="status"></p>
</header><section id="signals" aria-label="Signals"></section>
<label id="manual" hidden>Copy the selected text<textarea id="copyText" rows="4" readonly></textarea></label>
<details><summary>How drafts work</summary><p>Prepare a draft, then review and confirm it in chat. If the host cannot prepare a draft, copy the prompt and paste it yourself. Neither action marks the signal read. Ask your chat to acknowledge it after handling it.</p></details></main>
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
const promptGuard = trust => trust === 'trusted' ? 'Prompt Guard: Trusted (Unfenced)' : 'Prompt Guard: Protected (Fenced)';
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
function notify(text) { el('notice').textContent = text; }
function clearCopy() { copySeq++; copyItem = undefined; el('manual').hidden = true; el('copyText').value = ''; }
async function copy(text, item) {
  clearCopy();
  copyItem = item;
  const intent = copySeq;
  const current = () => host.kind === 'ready' && intent === copySeq;
  try { await navigator.clipboard.writeText(text); if (current()) { el('manual').hidden = true; el('copyText').value = ''; notify('Copied'); } }
  catch { if (!current()) return; el('copyText').value = text; el('manual').hidden = false; el('copyText').focus(); el('copyText').select(); notify('Use your system copy command.'); }
}
function element(tag, text, parent) {
  const child = document.createElement(tag); child.textContent = text; parent.append(child); return child;
}
function button(label, parent, action) { const b = element('button',label,parent); b.onclick = action; return b; }
const deliveryText = {
  unread:'Unread', pending:'Preparing draft…', staged:'Draft ready — review and confirm it in chat.',
  refused:'The host refused to prepare a draft. Try again or copy the prompt for chat.',
  unknown:'Draft outcome unknown. Check chat before trying again or pasting the prompt.',
};
function updateDelivery(item) {
  if (!item.card) return;
  const text = deliveryText[item.delivery];
  if (item.state.textContent !== text) item.state.textContent = text;
  item.deliver.textContent = {staged:'Prepare Draft Again',refused:'Try preparing again',unknown:'I checked chat — try again'}[item.delivery] || 'Prepare chat draft';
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
  if (previous?.card && previous.seq === signal.seq && previous.reference === signal.signal_ref) return;
  if (previous) retire(ref);
  const card = element('article','',el('signals'));
  element('h2',signal.from?.title || signal.from?.user || 'Incoming signal',card);
  element('small',promptGuard(signal.trust),card);
  const state = element('p','',card); state.className = 'badge'; state.setAttribute('role','status');
  element('pre',signal.message,card);
  const details = element('details','',card);
  element('summary','Signal details',details);
  element('p',signal.signal_ref,details);
  if (signal.from?.listener_id) element('p','Sender ID: '+signal.from.listener_id,details);
  if (signal.created_at_ms) element('p','Received: '+new Date(signal.created_at_ms).toLocaleString(),details);
  const actions = element('div','',card); actions.className = 'actions';
  const delivery = previous?.seq === signal.seq ? previous.delivery : 'unread';
  const item = previous?.seq === signal.seq ? previous : {};
  Object.assign(item,{card,state,seq:signal.seq,delivery,reference:signal.signal_ref}); items.set(ref,item);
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
  item.copyPrompt = button('Copy Prompt for Chat',actions,() => { if (items.get(ref) === item && !item.copyPrompt.disabled) return copy(signal.wake_prompt,item); });
  item.copyMessage = button('Copy signal message',actions,() => { if (items.get(ref) === item && !item.copyMessage.disabled) return copy(signal.message,item); });
}
function pickerOptions(nodes) {
  const picker = el('sessions');
  picker.replaceChildren(new Option('Select a session',''));
  nodes.forEach(n => picker.add(new Option(n.title ? n.title+' — '+n.session : n.session,n.session)));
  picker.disabled = !nodes.length; picker.value = '';
  picker.onchange = nodes.length ? () => select(nodes.find(n => n.session === picker.value)) : null;
}
function showAddress(target) {
  el('address').textContent = target?.display_address || '';
  el('copyNode').disabled = !target?.display_address;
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
    if (current.connection !== 'online') notify(host.canMessage ? '' : 'This host cannot prepare chat drafts. Use Copy Prompt for Chat.');
    current.connection = 'online';
    showAddress(target);
    if (el('signals').hidden) {
      el('signals').replaceChildren(...Array.from(items.values(), item => item.card).filter(Boolean));
      el('signals').hidden = false;
    }
    for (const ref of p.acked_signal_ids) if (retire(ref)) notify('Signal acknowledged');
    for (const ref of p.expired_signal_ids) if (retire(ref)) notify('Signal expired — not confirmed as handled');
    p.unread_signals.forEach(showSignal);
    const lease = leaseUntil ? new Date(leaseUntil).toLocaleString() : 'Not active';
    el('summary').textContent = 'Hub connected · '+p.total_unread_count+' unread · '+promptGuard(p.route_trust)+' · Lease until: '+lease+(p.oversized_skipped ? ' · Oversized signals omitted: '+p.oversized_skipped+'. Ask your chat to read the inbox.' : '');
    items.forEach(updateDelivery);
  } catch (e) {
    if (binding !== current) return;
    if (e.code === 'BINDING_REQUIRED') {
      binding = {kind:'lost',target}; pickerOptions([]);
      notify('Listener binding lost. Run cito_listen in your chat to reconnect.');
      el('summary').textContent = 'No active binding';
    } else {
      if (current.connection !== 'offline') notify('Inbox unavailable. Retrying automatically.');
      current.connection = 'offline'; el('summary').textContent = 'Hub unavailable · Waiting to verify inbox access';
    }
    clearProjection();
    items.forEach(updateDelivery);
  } finally { current.inFlight = false; }
}
function clearProjection() {
  clearCopy(); showAddress(null);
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
  el('summary').textContent = target ? 'Checking inbox…' : 'Select a listener session, or run cito_listen in your chat to create one.';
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
  if (!payload?.ok) notify('No listener binding. Run cito_listen in chat to reconnect.');
}
el('copyNode').onclick = () => { if (binding.kind === 'selected' && !el('copyNode').disabled) copy(binding.target.display_address); };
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
  el('summary').textContent = 'Waiting for listener result…';
  post({method:'ui/notifications/initialized',params:{}}); timer = setInterval(refresh,5000);
}).catch(() => { if (host.kind !== 'closed') el('summary').textContent = 'Could not connect to the host. Reopen Listener inbox to try again.'; });
</script></body></html>"##;
