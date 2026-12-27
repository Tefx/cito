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
  /* Bounded host tints preserve the contrast floor even for black/white inputs. */
  --paper:light-dark(#FAF9F6,#171615); --well:light-dark(#F2EFEA,#292724);
  --ink:light-dark(#24211E,#F5F0E9); --subtle-ink:light-dark(#57514B,#BDB5AB);
  --edge:light-dark(#776E64,#A3988B); --ring:light-dark(#1D4ED8,#AFC7FF);
  --canvas:color-mix(in srgb,var(--paper),var(--color-background-primary,var(--paper)) 8%);
  --inset:color-mix(in srgb,var(--well),var(--color-background-secondary,var(--well)) 8%);
  --text:color-mix(in srgb,var(--ink),var(--color-text-primary,var(--ink)) 8%);
  --muted:color-mix(in srgb,var(--subtle-ink),var(--color-text-secondary,var(--subtle-ink)) 8%);
  --control:color-mix(in srgb,var(--edge),var(--color-border-primary,var(--edge)) 8%);
  --focus:color-mix(in srgb,var(--ring),var(--color-ring-primary,var(--ring)) 8%);
  --hairline:light-dark(#DDD6CF,#3C3833); --primary:#2563EB; --primary-edge:light-dark(#2563EB,#698DF9); --on-primary:#FFFFFF;
  --unread:light-dark(#1D4ED8,#B7CAFF); --unread-bg:light-dark(#EBF1FF,#293653);
  --green:light-dark(#166534,#B2E0BC); --staged-bg:light-dark(#E8F4EA,#273E30);
  --active:light-dark(#14833F,#22C55E); --fault:light-dark(#B42332,#FFABA9);
  --fault-bg:light-dark(#FCE8E8,#422729); --warn-bg:light-dark(#FFF0DA,#42301A);
  --warn:light-dark(#85400C,#F4C389);
}
* { box-sizing:border-box; }
html { background:var(--canvas); color:var(--text); font:1rem/1.5 var(--font-sans,system-ui),sans-serif; overflow-wrap:anywhere; font-variant-numeric:tabular-nums; }
body { margin:0; padding:.75rem; font-size:.8125rem; }
main { max-width:42rem; margin:auto; }
.listener-row,#identity,.address-row,.signal-meta,.actions,.status-row,.status-row p,.manual-heading { display:flex; flex-wrap:wrap; align-items:center; gap:.375rem; min-width:0; }
h2,p,pre { margin:0; }
h2,#listener { font-size:.875rem; line-height:1.35; font-weight:650; }
#identity { flex:1 1 0; flex-wrap:nowrap; }
#dot { flex:none; width:8px; height:8px; border-radius:50%; background:var(--muted); }
#dot.online { background:var(--active); }
#dot.offline { background:var(--fault); }
#hub,#hint,.status { color:var(--muted); font-size:.75rem; }
#hub { flex:none; max-width:35%; }
.address-row { flex:0 0 46%; flex-wrap:nowrap; background:var(--inset); border:1px solid var(--hairline); border-radius:.4375rem; padding:.125rem; gap:.25rem; }
.address-row p { display:flex; flex:auto; min-width:0; padding-inline:.375rem; font-size:.75rem; user-select:text; }
#addressHead { overflow:hidden; text-overflow:ellipsis; white-space:nowrap; }
#addressTail { white-space:nowrap; }
#copyNode { flex:none; min-height:24px; padding:.0625rem .375rem; background:var(--canvas); }
@media (min-width:441px) { #identity:has(select:not([hidden])) ~ .address-row { flex-basis:40%; } }
@media (max-width:440px) { .address-row { flex-basis:100%; } #hint { flex-basis:100%; } }
.mono { font-family:var(--font-mono,ui-monospace),monospace; }
.status-row { margin-top:.25rem; gap:.25rem; }
#summary:empty,#sessionCount:empty { display:none; }
.message,article { margin-top:.5rem; }
.attention { color:var(--warn); background:var(--warn-bg); }
.fault { color:var(--fault); background:var(--fault-bg); }
.message,pre { padding:.5rem .625rem; border-radius:.4375rem; }
article { min-width:0; border-top:1px solid var(--hairline); padding:.625rem 0 .125rem; }
.signal-meta { margin-bottom:.375rem; }
.signal-meta h2 { margin-inline-end:auto; font-size:.8125rem; }
.signal-meta .message { margin:0; }
.signal-meta .pill { margin-inline-start:auto; }
.pill { display:inline-block; padding:.0625rem .4375rem; border-radius:1rem; font-size:.75rem; font-weight:600; }
.unread { color:var(--unread); background:var(--unread-bg); }
.staged { color:var(--green); background:var(--staged-bg); }
pre { white-space:pre-wrap; overflow-wrap:anywhere; font:inherit; font-size:.875rem; background:var(--inset); }
.actions { margin-top:.5rem; }
button,select,textarea { font:inherit; font-size:.75rem; min-width:0; max-width:100%; min-height:28px; background:var(--canvas); color:var(--text); border:1px solid var(--control); border-radius:.375rem; padding:.1875rem .5625rem; }
button,select,summary { cursor:pointer; }
button,select { font-weight:600; }
button { white-space:normal; overflow-wrap:anywhere; }
select { max-width:13rem; text-overflow:ellipsis; padding-inline:.375rem; background:var(--inset); }
button.primary:not(:disabled) { background:var(--primary); color:var(--on-primary); border-color:var(--primary-edge); }
button:disabled,select:disabled { color:var(--muted); opacity:1; cursor:default; }
:focus-visible { outline:3px solid var(--focus); outline-offset:2px; }
.details { display:contents; }
.details::details-content { flex-basis:100%; min-width:0; }
.details:not([open])::details-content { display:none; }
summary { display:block; min-height:28px; margin-inline-start:auto; padding:.3125rem .125rem; color:var(--muted); font-size:.75rem; }
summary::before { content:'▸' / ''; margin-inline-end:.375rem; }
details[open] > summary::before { content:'▾' / ''; }
.details p { margin:0 0 .5rem; font-size:.8125rem; color:var(--muted); }
#manual { display:block; font-size:.75rem; }
.manual-heading { justify-content:space-between; }
textarea { display:block; width:100%; margin-top:.375rem; resize:vertical; overflow-wrap:anywhere; }
textarea:focus { outline:3px solid var(--focus); outline-offset:2px; }
[hidden] { display:none !important; }
</style></head><body><main>
<header aria-label="Listener inbox">
<div class="listener-row"><div id="identity" hidden><span id="dot" aria-hidden="true"></span><p id="listener" hidden></p><select id="sessions" aria-label="Listener session" disabled hidden></select><span id="hub" hidden></span></div>
<p id="hint" hidden>Run cito_listen in chat</p>
<div id="addressRow" class="address-row" hidden><p id="address" class="mono"><span id="addressHead"></span><span id="addressTail"></span></p><button id="copyNode" disabled>Copy</button></div></div>
<div class="status status-row"><p role="status"><span id="summary">Connecting to host…</span><span id="retry" hidden>Retrying…</span><span id="unreadCount" hidden></span><span id="stagedCount" class="pill staged" hidden></span><span id="sessionCount"></span></p>
<details id="inboxDetails" class="details" hidden><summary>Details</summary><p id="selectedSession" hidden></p><p id="singleSession" hidden>1 session</p><p id="protected" hidden>Hub · Protected</p><p id="lease" hidden></p><p>The listener lease renews automatically while this inbox is open and connected.</p><p>Prepare a draft, then review and confirm it in chat. If the host cannot prepare a draft, use Copy Prompt and paste it yourself. Neither action marks the signal read. Ask your chat to acknowledge it after handling it.</p><p>On protected hubs, sender content is quoted in the prompt so chat can distinguish it from instructions.</p></details></div>
</header>
<p id="notice" class="message" role="status" hidden></p>
<p id="interrupted" class="message fault" hidden><strong>△ Connection interrupted</strong> — Stale signals hidden until inbox access is verified.</p>
<p id="oversized" class="message attention" hidden></p>
<label id="manual" class="message attention" hidden><span class="manual-heading"><strong>Copy manually (⌘C / Ctrl+C)</strong><span>Read-only</span></span><span id="copyLabel"></span><textarea id="copyText" class="mono" rows="3" readonly></textarea></label>
<section id="signals" aria-label="Signals" hidden></section>
</main>
<script>
'use strict';
const el = id => document.getElementById(id);
let nextId = 0, origin, timer, host = {kind:'starting'}, copySeq = 0, copyItem;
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
function post(frame) {
  // An opaque parent requires '*' outbound, but only 'null' is accepted inbound.
  window.parent.postMessage({jsonrpc:'2.0', ...frame}, !origin || origin === 'null' ? '*' : origin);
}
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
function status(text) {
  const summary = el('summary');
  const connection = binding.kind === 'selected' ? binding.connection : '';
  const offline = connection === 'offline';
  el('dot').className = connection;
  el('retry').hidden = el('interrupted').hidden = !offline;
  summary.className = offline ? 'pill fault' : '';
  if (summary.textContent !== text) summary.textContent = text;
}
function clearCopy() {
  copySeq++; copyItem = undefined; el('manual').hidden = true; el('copyText').value = '';
  el('copyLabel').textContent = ''; el('copyNode').textContent = 'Copy';
}
async function copy(text, label, item) {
  clearCopy();
  copyItem = item;
  const intent = copySeq;
  const current = () => host.kind === 'ready' && intent === copySeq;
  try {
    await navigator.clipboard.writeText(text);
    if (current()) {
      if (item) notify('Copied');
      else { el('copyNode').textContent = '✓ Copied'; notify(''); }
    }
  } catch {
    if (!current()) return;
    el('copyLabel').textContent = label; el('copyText').value = text; el('manual').hidden = false;
    notify(''); el('copyText').focus(); el('copyText').select(); el('copyText').scrollTop = 0;
  }
}
function element(tag, text, parent) {
  const child = document.createElement(tag); child.textContent = text; parent.append(child); return child;
}
function button(label, parent, action) { const b = element('button',label,parent); b.onclick = action; return b; }
const deliveryText = {
  pending:'Preparing draft…', staged:'✓ Draft staged · Still unread',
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
  item.unread.hidden = item.delivery === 'staged';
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
  if (previous?.card && previous.seq === signal.seq && previous.reference === signal.signal_ref) return;
  if (previous) retire(ref);
  const card = element('article','',el('signals'));
  const sender = signal.from?.title || signal.from?.user;
  const source = sender ? ' from '+sender : '';
  const meta = element('div','',card); meta.className = 'signal-meta';
  element('h2','← '+(sender || 'Incoming signal'),meta);
  const unread = element('span','Unread',meta); unread.className = 'pill unread';
  const state = element('span','',meta); state.setAttribute('role','status');
  element('pre',signal.message,card);
  const actions = element('div','',card); actions.className = 'actions';
  const delivery = previous?.seq === signal.seq ? previous.delivery : 'unread';
  const item = previous?.seq === signal.seq ? previous : {};
  Object.assign(item,{card,state,unread,seq:signal.seq,delivery,reference:signal.signal_ref}); items.set(ref,item);
  item.deliver = button('',actions,async () => {
    if (items.get(ref) !== item || item.deliver.disabled) return;
    const attemptId = binding.target.listener_id;
    const attempt = draftAttempt = {deck:decks.get(attemptId),item};
    item.delivery = 'pending'; items.forEach(updateDelivery); projectStaged();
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
    items.forEach(updateDelivery); projectStaged();
  });
  item.deliver.className = 'primary';
  item.copyPrompt = button('Copy Prompt',actions,() => { if (items.get(ref) === item && !item.copyPrompt.disabled) return copy(signal.wake_prompt,'Copy prompt'+source,item); });
  item.copyPrompt.className = host.canMessage ? '' : 'primary';
  const details = element('details','',actions); details.className = 'details';
  element('summary','Info',details);
  element('p','Signal: '+signal.signal_ref,details).className = 'mono';
  const senderId = signal.sender_id ?? signal.from?.listener_id;
  if (senderId) element('p','Sender ID: '+senderId,details).className = 'mono';
  const received = new Date(signal.created_at_ms);
  if (signal.created_at_ms && Number.isFinite(received.getTime())) {
    const time = element('time',received.toLocaleString(),element('p','Received: ',details));
    time.dateTime = received.toISOString();
  }
  item.copyMessage = button('Copy Message',details,() => { if (items.get(ref) === item && !item.copyMessage.disabled) return copy(signal.message,'Copy message'+source,item); });
}
function titleOf(node) {
  return node.title?.replace(/\bconv:[\da-f]{32}\b/gi,' ').trim().replace(/[\t\n\f\r ]+/g,' ') || 'Listener';
}
function pickerOptions(nodes) {
  const picker = el('sessions'), listener = el('listener'), details = el('inboxDetails');
  const count = nodes.length, single = nodes[0];
  el('identity').hidden = host.kind !== 'ready';
  el('hub').hidden = true;
  el('hint').hidden = !!count || host.kind !== 'ready';
  listener.hidden = count > 1 || host.kind !== 'ready';
  listener.textContent = count ? titleOf(single) : 'No active listener';
  details.hidden = !count;
  if (!count) details.open = false;
  el('selectedSession').hidden = true; el('selectedSession').textContent = '';
  el('sessionCount').textContent = count > 1 ? '· '+count+' sessions' : '';
  el('singleSession').hidden = count !== 1;
  const prompt = 'Select a session';
  picker.replaceChildren(new Option(prompt,''));
  if (count > 1) {
    const titles = nodes.map(titleOf), labels = titles.slice(), widths = nodes.map(() => 0);
    const key = label => label.replace(/\s+/g,' ');
    const countLabels = () => {
      const counts = new Map([[prompt,1]]);
      for (const label of labels) {
        const normalized = key(label);
        counts.set(normalized,(counts.get(normalized) || 0)+1);
      }
      return counts;
    };
    const original = countLabels();
    const tails = nodes.map(({session:sid,listener_id}) => {
      const raw = sid.startsWith('conv:') ? sid.slice(5) : sid;
      return sid === raw ? listener_id : raw;
    });
    // Only originally ambiguous titles move; literal titles keep their labels.
    let counts = original;
    for (;;) {
      let changed = false;
      labels.forEach((label,i) => {
        const tail = tails[i];
        if (original.get(key(titles[i])) === 1 || counts.get(key(label)) === 1 || widths[i] >= tail.length) return;
        widths[i] = Math.min(widths[i]*2 || 4,tail.length);
        labels[i] = titles[i]+' · #'+tail.slice(-widths[i]);
        changed = true;
      });
      if (!changed) break;
      counts = countLabels();
    }
    // At full width, reserve every current label before assigning ordinals.
    const used = new Set(counts.keys());
    nodes.forEach((node,i) => {
      const base = labels[i];
      let label = base;
      if (original.get(key(titles[i])) > 1 && counts.get(key(base)) > 1) {
        for (let ordinal = 2; used.has(key(label)); ordinal++) label = base+' · ('+ordinal+')';
        used.add(key(label));
      }
      picker.add(new Option(label,node.session));
    });
  }
  picker.hidden = picker.disabled = count <= 1; picker.value = '';
  picker.onchange = count > 1 ? () => select(nodes.find(n => n.session === picker.value),count) : null;
}
function showAddress(target) {
  const text = target?.display_address || '';
  const address = el('address');
  if (address.title !== text) {
    address.title = text;
    el('addressHead').textContent = text.length > 16 ? text.slice(0,-9) : text;
    el('addressTail').textContent = text.length > 16 ? text.slice(-9) : '';
  }
  el('copyNode').disabled = el('addressRow').hidden = !text;
}
function projectStaged() {
  const count = binding.kind === 'selected' && binding.connection === 'online' ?
    [...items.values()].filter(item => item.delivery === 'staged').length : 0;
  const staged = el('stagedCount');
  const text = count ? '✓ '+count+' staged' : '';
  if (staged.textContent !== text) staged.textContent = text;
  staged.hidden = !count;
}
function projectInbox(p, leaseUntil) {
  const count = p?.total_unread_count ?? 0;
  const skipped = p?.oversized_skipped ?? 0;
  const unread = el('unreadCount');
  const text = p ? (count ? count+' unread' : ' · 0 unread') : '';
  unread.className = count ? 'pill unread' : '';
  if (unread.textContent !== text) unread.textContent = text;
  unread.hidden = !p;
  el('protected').hidden = !p || p.route_trust === 'trusted';
  el('lease').hidden = !leaseUntil;
  el('lease').textContent = leaseUntil ? 'Lease until: '+new Date(leaseUntil).toLocaleString() : '';
  el('oversized').hidden = !skipped;
  el('oversized').textContent = !skipped ? '' :
    '△ '+skipped+' oversized signal'+(skipped === 1 ? '' : 's')+' omitted — Ask your chat to run cito_inbox.';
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
    status('Connected');
    projectInbox(p,leaseUntil);
    items.forEach(updateDelivery); projectStaged();
  } catch (e) {
    if (binding !== current) return;
    if (e.code === 'BINDING_REQUIRED') {
      binding = {kind:'lost',target}; pickerOptions([]);
      status('Inbox disconnected.');
    } else {
      current.connection = 'offline';
      status('△ Hub unavailable');
    }
    notify(''); clearProjection();
    items.forEach(updateDelivery);
  } finally { current.inFlight = false; }
}
function clearProjection() {
  clearCopy(); showAddress(null); projectInbox();
  el('stagedCount').textContent = ''; el('stagedCount').hidden = true;
  el('signals').hidden = true;
  el('signals').replaceChildren();
}
function select(target, count = 0) {
  clearProjection(); notify('');
  const selected = el('selectedSession');
  selected.textContent = target && count > 1 ? el('sessions').selectedOptions[0].textContent : '';
  selected.hidden = !selected.textContent;
  el('sessions').title = selected.textContent;
  el('hub').hidden = !target?.hub;
  el('hub').textContent = target?.hub ? '· '+target.hub : '';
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
  status(target ? 'Checking inbox…' : count ? 'Choose a session to check its inbox.' :
    host.kind === 'closed' ? 'Inbox closed.' : '');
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
  if (target && nodes.length > 1) el('sessions').value = target.session;
  select(target,nodes.length);
  if (!payload?.ok) status(payload?.error_code === 'BINDING_REQUIRED' ? 'Inbox disconnected.' : 'No listener binding.');
}
el('copyNode').onclick = () => { if (binding.kind === 'selected' && !el('copyNode').disabled) return copy(binding.target.display_address,'Copy listener address'); };
// MCP Apps style variables are optional. Import only the tokens this UI uses,
// never styles.css, arbitrary CSS expressions, or host-specified layout values.
const hostColors = ['--color-background-primary','--color-background-secondary',
  '--color-text-primary','--color-text-secondary','--color-border-primary','--color-ring-primary'];
function color(value) {
  if (/^#(?:[\da-f]{3}|[\da-f]{6})$/i.test(value)) return true;
  const rgb = value.match(/^rgb\( *(\d{1,3}) *, *(\d{1,3}) *, *(\d{1,3}) *\)$/i) ??
    value.match(/^rgb\( *(\d{1,3}) +(\d{1,3}) +(\d{1,3}) *\)$/i);
  return !!rgb && rgb.slice(1).every(n => Number(n) <= 255);
}
function font(value) {
  return value.split(',').every(part => /^(?:[\w-]+(?: +[\w-]+)*|"[\w -]+"|'[\w -]+')$/.test(part.trim()));
}
function theme(ctx) {
  const style = document.documentElement?.style;
  if (!style?.setProperty) return;
  if (ctx?.theme === 'light' || ctx?.theme === 'dark') style.setProperty('color-scheme',ctx.theme);
  const vars = ctx?.styles?.variables;
  if (!vars || typeof vars !== 'object' || Array.isArray(vars)) return;
  for (const key of [...hostColors,'--font-sans','--font-mono']) {
    if (!Object.hasOwn(vars,key)) continue;
    const value = vars[key];
    if (typeof value === 'string' && value.length <= 160 && !/[;{}<>]|(?:url|var)\s*\(/i.test(value) &&
        (hostColors.includes(key) ? color(value.trim()) : font(value))) style.setProperty(key,value.trim());
    else style.removeProperty(key);
  }
}
window.addEventListener('message', e => {
  const f = e.data;
  if (e.source !== window.parent || (origin !== undefined && e.origin !== origin) || f?.jsonrpc !== '2.0') return;
  if (!f.method && pending.has(f.id)) {
    if (host.kind === 'starting' && !f.error && f.result && !f.result.isError) origin = e.origin;
    pending.get(f.id)(f); pending.delete(f.id);
  } else if (host.kind === 'ready' && f.method === 'ui/notifications/tool-result') bind(f.params);
  else if (host.kind === 'ready' && f.method === 'ui/notifications/host-context-changed') theme(f.params);
  else if (f.method === 'ui/resource-teardown') { host = {kind:'closed'}; decks.clear(); pickerOptions([]); select(null); clearInterval(timer); post({id:f.id,result:{}}); }
});
request('ui/initialize',{appInfo:{name:'Listener inbox',version:'1.0.0'},appCapabilities:{},protocolVersion:'2026-01-26'}).then(result => {
  if (host.kind === 'closed') return;
  host = {kind:'ready',canMessage:!!result.hostCapabilities?.message}; theme(result.hostContext);
  pickerOptions([]); status('');
  post({method:'ui/notifications/initialized',params:{}}); timer = setInterval(refresh,5000);
}).catch(() => { if (host.kind !== 'closed') status('Could not connect to the host. Reopen Listener inbox to try again.'); });
</script></body></html>"##;
