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
    json!({"signal_id":format_signal_reference(hub,id,false), "signal_ref":reference, "seq":row["seq"],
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
article { margin:.8rem 0; padding:.8rem; border-radius:.6rem; background:var(--panel); }
p { margin:.5rem 0; } pre { white-space:pre-wrap; font:inherit; max-height:10rem; overflow:auto; }
.actions { display:flex; flex-wrap:wrap; gap:.4rem; } button,select,textarea { font:inherit; min-width:0; max-width:100%; background:var(--bg); color:var(--accent); border:1px solid currentColor; border-radius:.35rem; padding:.35em .55em; }
button { cursor:pointer; white-space:normal; overflow-wrap:anywhere; } button:disabled { color:var(--muted); cursor:default; }
:focus-visible { outline:3px solid var(--accent); outline-offset:2px; }
small,#summary { color:var(--muted); } .badge { font-weight:600; color:var(--warn); }
textarea { display:block; width:100%; } [hidden] { display:none !important; }
</style></head><body><main>
<h1>Listener inbox</h1><label>Session <select id="sessions" disabled><option>Select a session</option></select></label>
<p id="address"></p><div class="actions"><button id="copyNode" disabled>Copy node address</button></div>
<p id="summary">Connecting to host…</p><p id="notice" role="status"></p>
<label id="manual" hidden>Copy the selected text<textarea id="copyText" rows="4" readonly></textarea></label>
<section id="signals" aria-label="Signals"></section>
<details><summary>How delivery works</summary><p>Sending puts a prompt in your chat input. Review it and confirm in your chat, or choose Copy Prompt for Chat and paste it yourself. Sending does not mark the signal as handled. Ask your chat to acknowledge it after handling it.</p></details></main>
<script>
'use strict';
const el = id => document.getElementById(id);
let nextId = 0, origin = '*', timer, host = {kind:'starting'}, copySeq = 0;
let binding = {kind:'none'};
const pending = new Map(), items = new Map();
const renewWithinMs = 5 * 60 * 1000;
const promptGuard = trust => trust === 'trusted' ? 'Prompt Guard: Trusted (Unfenced)' : 'Prompt Guard: Protected (Fenced)';
function post(frame) { window.parent.postMessage({jsonrpc:'2.0', ...frame}, origin); }
function request(method, params) {
  return new Promise((resolve,reject) => {
    const id = ++nextId;
    const timeout = setTimeout(() => { pending.delete(id); reject(new Error('Host did not respond')); }, 15000);
    pending.set(id, frame => { clearTimeout(timeout); frame.error || frame.result?.isError ? reject(Object.assign(new Error(frame.error?.message || frame.result?.structuredContent?.message || 'Host declined the request'), {code:frame.result?.structuredContent?.error_code})) : resolve(frame.result); });
    post({id,method,params});
  });
}
function notify(text) { el('notice').textContent = text; }
function clearCopy() { copySeq++; el('manual').hidden = true; el('copyText').value = ''; }
async function copy(text) {
  const intent = ++copySeq;
  const current = () => host.kind === 'ready' && intent === copySeq;
  try { await navigator.clipboard.writeText(text); if (current()) { el('manual').hidden = true; el('copyText').value = ''; notify('Copied'); } }
  catch { if (!current()) return; el('copyText').value = text; el('manual').hidden = false; el('copyText').focus(); el('copyText').select(); notify('Use your system copy command.'); }
}
function element(tag, text, parent) {
  const child = document.createElement(tag); child.textContent = text; parent.append(child); return child;
}
function button(label, parent, action) { const b = element('button',label,parent); b.onclick = action; return b; }
const deliveryText = {
  unread:'Unread', sending:'Sending to chat input…', sent:'Sent to chat input — confirm in your chat',
  failed:'Host could not deliver. Try again or copy the prompt for chat.', expired:'Expired — not confirmed as handled',
};
function updateDelivery(item) {
  item.state.textContent = deliveryText[item.delivery];
  item.deliver.textContent = item.delivery === 'sent' || item.delivery === 'failed' ? 'Send Again' : 'Send to Chat';
  item.deliver.disabled = binding.kind !== 'selected' || binding.connection !== 'online' || !host.canMessage
    || item.delivery === 'sending' || item.delivery === 'expired';
}
function showSignal(signal) {
  const ref = signal.signal_ref;
  const previous = items.get(ref);
  if (previous?.seq === signal.seq) return;
  if (previous) previous.card.remove();
  const card = element('article','',el('signals'));
  element('h2',signal.from?.title || signal.from?.user || 'Incoming signal',card);
  element('small',promptGuard(signal.trust),card);
  const state = element('p','',card); state.className = 'badge'; state.setAttribute('role','status');
  element('pre',signal.message,card).tabIndex = 0;
  const actions = element('div','',card); actions.className = 'actions';
  const item = {card,state,seq:signal.seq,delivery:'unread'}; items.set(ref,item);
  item.deliver = button('',actions,async () => {
    if (item.deliver.disabled) return;
    item.delivery = 'sending'; updateDelivery(item);
    let delivery;
    try {
      await request('ui/message',{role:'user',content:[{type:'text',text:signal.wake_prompt}]});
      delivery = 'sent';
    } catch { delivery = 'failed'; }
    if (items.get(ref) === item && item.delivery === 'sending') {
      item.delivery = delivery; updateDelivery(item);
    }
  });
  button('Copy Prompt for Chat',actions,() => copy(signal.wake_prompt));
  button('Copy signal message',actions,() => copy(signal.message));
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
    const watched = [...items].filter(([,item]) => item.delivery !== 'expired').map(([ref]) => ref);
    const args = {session:target.session};
    const meta = {'cito/bindingGeneration':target.binding_generation};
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
    if (current.connection !== 'online') notify('Connected to '+(target.display_address || target.session));
    current.connection = 'online';
    for (const ref of p.acked_signal_ids) {
      const item = items.get(ref); if (item) { item.card.remove(); items.delete(ref); notify('Signal acknowledged'); }
    }
    for (const ref of p.expired_signal_ids) {
      const item = items.get(ref); if (item) item.delivery = 'expired';
    }
    p.unread_signals.forEach(showSignal);
    const lease = leaseUntil ? new Date(leaseUntil).toLocaleString() : 'Not active';
    el('summary').textContent = p.total_unread_count+' unread · '+promptGuard(p.route_trust)+' · Lease until: '+lease+(p.oversized_skipped ? ' · Oversized signals omitted: '+p.oversized_skipped+'. Ask your chat to read the inbox.' : '');
    items.forEach(updateDelivery);
  } catch (e) {
    if (binding !== current) return;
    if (e.code === 'BINDING_REQUIRED') {
      binding = {kind:'lost',target}; pickerOptions([]); showAddress(null); clearCopy();
      notify('Listener binding lost. Run cito_listen in your chat to reconnect.');
      el('summary').textContent = 'No active binding';
    } else {
      if (current.connection !== 'offline') notify('Inbox unavailable. Retrying automatically.');
      current.connection = 'offline'; el('summary').textContent = e.message;
    }
    items.forEach(updateDelivery);
  } finally { current.inFlight = false; }
}
function select(target) {
  clearCopy(); notify('');
  if (!target || binding.target?.listener_id !== target.listener_id || binding.target?.binding_generation !== target.binding_generation) {
    items.clear(); el('signals').replaceChildren();
  }
  binding = target ? {kind:'selected',target,connection:'checking'} : {kind:'none'};
  items.forEach(updateDelivery);
  showAddress(target);
  el('summary').textContent = target ? 'Checking inbox…' : 'Select a listener session, or run cito_listen in your chat to create one.';
  refresh();
}
function bind(result) {
  const payload = result.structuredContent;
  const nodes = payload?.ok ? payload.nodes || [payload] : [];
  pickerOptions(nodes);
  const target = nodes.find(n => n.session === payload.session) ?? (nodes.length === 1 ? nodes[0] : null);
  if (target) el('sessions').value = target.session;
  select(target);
  if (!payload?.ok) notify(payload?.message || 'No listener result');
}
el('copyNode').onclick = () => { if (binding.kind === 'selected' && binding.target.display_address) copy(binding.target.display_address); };
function theme(ctx) { if (ctx?.theme === 'light' || ctx?.theme === 'dark') document.documentElement.style.colorScheme = ctx.theme; }
window.addEventListener('message', e => {
  const f = e.data;
  if (e.source !== window.parent || (origin !== '*' && e.origin !== origin) || f?.jsonrpc !== '2.0') return;
  if (!f.method && pending.has(f.id)) {
    if (origin === '*' && e.origin !== 'null') origin = e.origin;
    pending.get(f.id)(f); pending.delete(f.id);
  } else if (host.kind === 'ready' && f.method === 'ui/notifications/tool-result') bind(f.params);
  else if (host.kind === 'ready' && f.method === 'ui/notifications/host-context-changed') theme(f.params);
  else if (f.method === 'ui/resource-teardown') { host = {kind:'closed'}; pickerOptions([]); select(null); clearInterval(timer); post({id:f.id,result:{}}); }
});
request('ui/initialize',{appInfo:{name:'Listener inbox',version:'1.0.0'},appCapabilities:{},protocolVersion:'2026-01-26'}).then(result => {
  if (host.kind === 'closed') return;
  host = {kind:'ready',canMessage:!!result.hostCapabilities?.message}; theme(result.hostContext);
  el('summary').textContent = 'Waiting for listener result…';
  post({method:'ui/notifications/initialized',params:{}}); timer = setInterval(refresh,5000);
}).catch(e => { if (host.kind !== 'closed') el('summary').textContent = e.message; });
</script></body></html>"##;
