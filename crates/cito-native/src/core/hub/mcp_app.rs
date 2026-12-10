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
<p id="address"></p><div class="actions"><button id="copyNode" disabled>Copy node address</button><button id="renew" disabled>Renew lease</button></div>
<p id="summary">Connecting to host…</p><p id="notice" role="status"></p>
<label id="manual" hidden>Copy the selected text<textarea id="copyText" rows="4" readonly></textarea></label>
<section id="signals" aria-label="Signals"></section>
<details><summary>How delivery works</summary><p>Sending to chat does not acknowledge a signal. Read truncated bodies with <code>cito_inbox(ack_all: false)</code>. After handling, use <code>cito_inbox(ack_ids: [...])</code> with the signal reference.</p></details></main>
<script>
'use strict';
const el = id => document.getElementById(id);
let nextId = 0, origin = '*', timer, ready = false, disposed = false, canMessage = false, node = null, selectionSeq = 0, copySeq = 0, polling = null, connection = '';
const pending = new Map(), items = new Map();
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
function transition(state, text) { if (connection !== state) { connection = state; notify(text); } }
async function copy(text) {
  const seq = selectionSeq, intent = ++copySeq;
  const current = () => ready && seq === selectionSeq && intent === copySeq;
  try { await navigator.clipboard.writeText(text); if (current()) { el('manual').hidden = true; el('copyText').value = ''; notify('Copied'); } }
  catch { if (!current()) return; el('copyText').value = text; el('manual').hidden = false; el('copyText').focus(); el('copyText').select(); notify('Use your system copy command.'); }
}
function element(tag, text, parent) {
  const child = document.createElement(tag); child.textContent = text; parent.append(child); return child;
}
function button(label, parent, action) { const b = element('button',label,parent); b.onclick = action; return b; }
function updateDelivery(item) {
  item.deliver.disabled = item.status !== 'unread' || item.sending || !canMessage || !ready || connection === 'unbound';
}
function showSignal(signal) {
  const ref = signal.signal_ref;
  const previous = items.get(ref);
  if (previous && previous.seq === signal.seq) {
    if (previous.status !== 'expired') previous.status = 'unread';
    updateDelivery(previous); return;
  }
  if (previous) previous.card.remove();
  const card = element('article','',el('signals'));
  element('h2',signal.from?.title || signal.from?.user || 'Incoming signal',card);
  element('small',ref+' · '+signal.trust,card);
  const state = element('p','Unread',card); state.className = 'badge'; state.setAttribute('role','status');
  element('pre',signal.message,card).tabIndex = 0;
  const actions = element('div','',card); actions.className = 'actions';
  const item = {card,state,seq:signal.seq,status:'unread',sending:false}; items.set(ref,item);
  item.deliver = button('Deliver to Conversation',actions,async () => {
    item.sending = true; updateDelivery(item);
    try {
      await request('ui/message',{role:'user',content:[{type:'text',text:signal.wake_prompt}]});
      if (item.status !== 'expired') state.textContent = 'Sent to chat input — confirm in host to process';
    } catch { if (item.status !== 'expired') state.textContent = 'Host could not deliver. Copy the wake prompt to continue.'; }
    finally { item.sending = false; updateDelivery(item); }
  });
  updateDelivery(item);
  button('Copy Wake Prompt',actions,() => copy(signal.wake_prompt));
  button('Copy signal message',actions,() => copy(signal.message));
}
async function refresh() {
  const target = node, seq = selectionSeq;
  if (!ready || !target || polling === seq) return;
  polling = seq;
  try {
    const watched = [...items].filter(([,item]) => item.status !== 'expired').map(([ref]) => ref);
    const result = await request('tools/call',{name:'cito_poll',arguments:{session:target.session,watched_signal_ids:watched}});
    if (!ready || seq !== selectionSeq) return;
    const p = result.structuredContent;
    target.about = p.about;
    transition('connected', 'Connected to '+target.session);
    for (const ref of p.acked_signal_ids) {
      const item = items.get(ref); if (item) { item.card.remove(); items.delete(ref); notify('Acknowledged: '+ref); }
    }
    for (const ref of p.expired_signal_ids) {
      const item = items.get(ref); if (item) { item.status = 'expired'; updateDelivery(item); item.state.textContent = 'Expired — not confirmed as handled'; }
    }
    p.unread_signals.forEach(showSignal);
    const lease = p.lease_until_ms ? new Date(p.lease_until_ms).toLocaleString() : 'Not active';
    el('summary').textContent = p.total_unread_count+' unread · Route: '+p.route_trust+' · Lease until: '+lease+(p.oversized_skipped ? ' · Oversized signals omitted: '+p.oversized_skipped+'. Read with cito_inbox(ack_all: false).' : '');
  } catch (e) {
    if (!ready || seq !== selectionSeq) return;
    if (e.code === 'BINDING_REQUIRED') {
      const message = 'Listener binding lost. Call cito_listen to reconnect.';
      transition('unbound', message); el('summary').textContent = message;
      for (const item of items.values()) {
        if (item.status !== 'expired') item.status = 'unconfirmed';
        updateDelivery(item);
      }
    } else { el('summary').textContent = e.message; if (connection !== 'unbound') transition('offline', e.message); }
  } finally { if (polling === seq) polling = null; }
}
function select(target) {
  selectionSeq++;
  if (!target || node?.listener_id !== target.listener_id || node?.binding_generation !== target.binding_generation) {
    connection = '';
    items.clear(); el('signals').replaceChildren(); notify(''); el('manual').hidden = true; el('copyText').value = '';
  }
  node = target || null;
  el('address').textContent = node?.scoped_id || '';
  el('copyNode').disabled = !node; el('renew').disabled = !node;
  el('summary').textContent = node ? 'Checking inbox…' : 'Select a listener session, or call cito_listen to create one.';
  refresh();
}
function bind(result) {
  const payload = result.structuredContent;
  if (!payload || !payload.ok) { select(null); notify(payload?.message || 'No listener result'); return; }
  const nodes = payload.nodes || [payload];
  const picker = el('sessions'); picker.replaceChildren(new Option('Select a session',''));
  nodes.forEach(n => picker.add(new Option(n.session,n.session)));
  picker.disabled = !nodes.length;
  picker.value = payload.session || (nodes.length === 1 ? nodes[0].session : '');
  picker.onchange = () => select(nodes.find(n => n.session === picker.value)); picker.onchange();
}
el('copyNode').onclick = () => { if (node) copy(node.scoped_id); };
el('renew').onclick = async () => {
  const target = node, seq = selectionSeq; if (!ready || !target) return; el('renew').disabled = true;
  try {
    await request('tools/call',{name:'cito_listen',arguments:{session:target.session,about:target.about},_meta:{'cito/renewLease':true}});
    if (ready && seq === selectionSeq) { notify('Lease renewed'); refresh(); }
  } catch (e) { if (ready && seq === selectionSeq) notify(e.message); }
  finally { if (ready && seq === selectionSeq) el('renew').disabled = false; }
};
function theme(ctx) { if (ctx?.theme === 'light' || ctx?.theme === 'dark') document.documentElement.style.colorScheme = ctx.theme; }
window.addEventListener('message', e => {
  const f = e.data;
  if (e.source !== window.parent || (origin !== '*' && e.origin !== origin) || f?.jsonrpc !== '2.0') return;
  if (!f.method && pending.has(f.id)) {
    if (origin === '*' && e.origin !== 'null') origin = e.origin;
    pending.get(f.id)(f); pending.delete(f.id);
  } else if (ready && f.method === 'ui/notifications/tool-result') bind(f.params);
  else if (ready && f.method === 'ui/notifications/host-context-changed') theme(f.params);
  else if (f.method === 'ui/resource-teardown') { disposed = true; ready = false; select(null); clearInterval(timer); post({id:f.id,result:{}}); }
});
request('ui/initialize',{appInfo:{name:'Listener inbox',version:'1.0.0'},appCapabilities:{},protocolVersion:'2026-01-26'}).then(host => {
  if (disposed) return;
  ready = true; canMessage = !!host.hostCapabilities?.message; theme(host.hostContext);
  el('summary').textContent = 'Waiting for listener result…';
  post({method:'ui/notifications/initialized',params:{}}); timer = setInterval(refresh,5000);
}).catch(e => { if (!disposed) el('summary').textContent = e.message; });
</script></body></html>"##;
