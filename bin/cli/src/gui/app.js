const sessionToken = document.currentScript.dataset.session;
const actions = new Map(Object.entries({toggleNym,syncWallet,copyAddr,resolveRecipient,proposeSend,runReverseLookup,loadHistory,verifyResolver,confirmSend,declineSend,
  tab: el=>switchTab(el.dataset.tab,el), handle: el=>setHandle(el.dataset.name)}));
document.addEventListener('click', async event=>{
  const el=event.target.closest('[data-action]');
  if (el && !el.disabled) {
    try { await actions.get(el.dataset.action)?.(el); }
    catch(e) { showBanner('sendFeedback','err',e.message); }
  }
});
document.getElementById('amountZats').addEventListener('input',updateTazPreview);

let currentStatus = null;
let nymBusy = false;
let lastMixState = 'starting';
let lastNymStateKey = '';
let lastIndexerStateKey = '';
const activeTimers = new Map();

/* RAF-throttled delegated spotlight (zero layout thrashing) */
let spotlightRaf = 0;
let lastPointerEvent = null;
document.addEventListener('pointermove', e => {
  lastPointerEvent = e;
  if (spotlightRaf) return;
  spotlightRaf = requestAnimationFrame(() => {
    spotlightRaf = 0;
    const ev = lastPointerEvent;
    if (!ev) return;
    const card = ev.target && ev.target.closest ? ev.target.closest('.bento') : null;
    if (!card) return;
    const r = card.getBoundingClientRect();
    card.style.setProperty('--mx', (ev.clientX - r.left).toFixed(1) + 'px');
    card.style.setProperty('--my', (ev.clientY - r.top).toFixed(1) + 'px');
  });
}, { passive: true });

function esc(s) {
  return String(s ?? '').replace(/[&<>"']/g, c => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;'
  }[c]));
}

function fmtTaz(zats) { return (Number(zats || 0) / 1e8).toFixed(8); }

function toast(msg, kind = 'ok') {
  const el = document.createElement('div');
  el.className = 'toast ' + kind;
  el.textContent = msg;
  el.addEventListener('animationend', () => el.remove(), { once: true });
  document.getElementById('toastWrap').appendChild(el);
}

/* Offset-based sliding tab indicator (zero border/scroll drift, zero initial flash) */
function updateIndicator(btn, animate) {
  const ind = document.getElementById('segIndicator');
  if (!btn || !ind) return;
  if (!animate) ind.classList.remove('ready');
  ind.style.width = btn.offsetWidth + 'px';
  ind.style.transform = `translate3d(${btn.offsetLeft}px, 0, 0)`;
  if (!animate) {
    requestAnimationFrame(() => ind.classList.add('ready'));
  }
}

function switchTab(name, btn) {
  document.querySelectorAll('.seg-btn').forEach(b => b.classList.toggle('active', b === btn));
  document.querySelectorAll('.view').forEach(v => v.classList.toggle('active', v.id === 'view-' + name));
  updateIndicator(btn, true);
  // History lookup is an explicit user action.
}

function setHandle(h) {
  const inp = document.getElementById('znsName');
  inp.value = h;
  inp.focus();
}

function updateTazPreview() {
  const z = Number(document.getElementById('amountZats').value || 0);
  document.getElementById('tazPreview').textContent = fmtTaz(z) + ' TAZ';
}

/* Only mutate mixnet DOM when state actually transitions (prevents animation restart stutter) */
function setMixnetVisual(state) {
  if (state === lastMixState) return;
  lastMixState = state;
  const viz = document.getElementById('mixViz');
  const right = document.getElementById('mixCaptionRight');
  viz.dataset.state = state;
  if (state === 'busy') {
    right.textContent = 'WORKING…';
    right.style.color = 'var(--yellow)';
  } else if (state === 'ready') {
    right.textContent = 'NYM READY';
    right.style.color = 'var(--mint)';
  } else if (state === 'off') {
    right.textContent = 'REFUSED (OFF)';
    right.style.color = 'var(--coral)';
  } else {
    right.textContent = 'BOOTSTRAPPING…';
    right.style.color = 'var(--yellow)';
  }
}

async function api(method, path, body) {
  const opts = { method, headers: {'X-Zingo-Session': sessionToken} };
  if (method === 'POST') body ??= {};
  if (body !== undefined) {
    opts.headers['Content-Type'] = 'application/json';
    opts.body = JSON.stringify(body);
  }
  const resp = await fetch(path, opts);
  const data = await resp.json().catch(() => ({ error: 'Invalid JSON response' }));
  if (!resp.ok) throw new Error(data.error || ('HTTP ' + resp.status));
  return data;
}

async function refreshStatus() {
  try {
    const s = await api('GET', '/api/status');
    currentStatus = s;
    document.getElementById('chainTag').textContent = s.chain.toUpperCase();

    /* Preserve LED DOM nodes so CSS pulse never restarts on 3s poll */
    const idxKey = s.online + ':' + s.indexer;
    if (idxKey !== lastIndexerStateKey) {
      lastIndexerStateKey = idxKey;
      document.getElementById('indexerPill').className = 'status-pill ' + (s.online ? 'mint' : 'coral');
      document.getElementById('indexerText').textContent = 'Indexer: ' + s.indexer;
    }

    const nymKey = s.nym_status;
    if (nymKey !== lastNymStateKey) {
      lastNymStateKey = nymKey;
      let cls = 'yellow', pulse = true;
      if (s.nym_status === 'ready') { cls = 'mint'; pulse = false; }
      else if (s.nym_status === 'off' || s.nym_status === 'stopped') { cls = 'coral'; pulse = false; }
      document.getElementById('nymPill').className = 'status-pill ' + cls;
      document.getElementById('nymDot').classList.toggle('pulse', pulse);
      document.getElementById('nymText').textContent = 'Nym: ' + s.nym_status;
    }

    if (!nymBusy) {
      setMixnetVisual(s.nym_status === 'ready' ? 'ready' : (s.nym_enabled ? 'starting' : 'off'));
    }

    document.getElementById('toggleNymLabel').textContent = s.nym_enabled ? 'Mixnet: ON' : 'Mixnet: OFF';
    document.getElementById('balTotal').textContent = fmtTaz(s.balance.total_zats);
    document.getElementById('balSpend').textContent = Number(s.balance.confirmed_zats || 0).toLocaleString();
    document.getElementById('balIron').textContent = Number(s.balance.ironwood_zats || 0).toLocaleString();
    document.getElementById('balOrch').textContent = Number(s.balance.orchard_zats || 0).toLocaleString();
    document.getElementById('balSap').textContent = Number(s.balance.sapling_zats || 0).toLocaleString();
    document.getElementById('balShield').textContent = Number(s.balance.shielded_zats).toLocaleString();
    document.getElementById('balTransparent').textContent = Number(s.balance.transparent_zats).toLocaleString();
    if (!s.balance.available) for(const id of ['balTotal','balTransparent','balShield','balSpend','balIron','balOrch','balSap']) document.getElementById(id).textContent='Unavailable';
    document.getElementById('heightLabel').textContent = 'BLK ' + s.wallet_height;
    document.getElementById('cacheLabel').textContent = s.cache_entries + ' CACHED';
    document.getElementById('receiveAddr').textContent = s.receive_address || '(no unified address)';
  } catch (e) { console.error(e); }
}

async function copyAddr() {
  const txt = document.getElementById('receiveAddr').textContent;
  if (!txt || txt.startsWith('(')) return;
  await navigator.clipboard.writeText(txt);
  toast('Unified Testnet address copied');
}

async function toggleNym() {
  if (!currentStatus) return;
  const target = !currentStatus.nym_enabled;
  const btn = document.getElementById('toggleNymBtn');
  btn.disabled = true;
  document.getElementById('toggleNymLabel').textContent = target ? 'Enabling…' : 'Disabling…';
  try {
    await api('POST', '/api/network/toggle', { enabled: target });
    document.getElementById('proposalArea').replaceChildren();
    toast(target ? 'Nym Mixnet starting…' : 'Nym Mixnet OFF — ZNS calls will now refuse', target ? 'ok' : 'err');
    await refreshStatus();
  } catch (e) {
    toast(e.message, 'err');
  } finally {
    btn.disabled = false;
  }
}

async function syncWallet() {
  const btn = document.getElementById('syncBtn');
  btn.disabled = true;
  try {
    const r = await api('POST', '/api/sync');
    toast('Wallet sync: ' + r.status.replace(/_/g, ' '));
    await refreshStatus();
  } catch (e) {
    toast(e.message, 'err');
  } finally {
    btn.disabled = false;
  }
}

function showBanner(id, kind, msg) {
  stopShimmer(id);
  const icon = kind === 'err'
    ? '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><circle cx="12" cy="12" r="10"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/></svg>'
    : kind === 'warn'
    ? '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg>'
    : '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><path d="m9 11 3 3L22 4"/></svg>';
  document.getElementById(id).innerHTML = `<div class="banner ${kind}">${icon}<div>${esc(msg)}</div></div>`;
}

function stopShimmer(targetId) {
  const prev = activeTimers.get(targetId);
  if (prev) {
    clearInterval(prev);
    activeTimers.delete(targetId);
  }
}

function startShimmer(targetId, label) {
  stopShimmer(targetId);
  const t0 = performance.now();
  const timerId = 'tmr_' + targetId;
  document.getElementById(targetId).innerHTML = `
    <div class="shimmer-box">
      <div style="display:flex;justify-content:space-between;font-size:11.5px;color:var(--yellow);font-family:var(--mono);margin-bottom:12px">
        <span>${esc(label)}</span>
        <span id="${timerId}">0.0s</span>
      </div>
      <div class="shimmer-line" style="width:52%"></div>
      <div class="shimmer-line" style="width:94%"></div>
      <div class="shimmer-line" style="width:72%;margin-bottom:0"></div>
    </div>`;
  const handle = setInterval(() => {
    const el = document.getElementById(timerId);
    if (!el) return stopShimmer(targetId);
    el.textContent = ((performance.now() - t0) / 1000).toFixed(1) + 's';
  }, 100);
  activeTimers.set(targetId, handle);
}

function renderPreview(d) {
  stopShimmer('previewArea');
  document.getElementById('previewBadge').textContent = `${d.elapsed_ms} MS · NYM`;
  document.getElementById('previewBadge').style.color = 'var(--mint)';

  let profileHtml = '';
  if (d.profile.state === 'found') {
    const p = d.profile;
    const display = p.display_name || p.username;
    const initials = display.split(/\s+/).map(w => w[0]).join('').slice(0, 2).toUpperCase();
    const badge = p.address_verified
      ? '<span class="status-pill mint" style="padding:3px 9px;font-size:10.5px"><span class="dot"></span>DIRECTORY ADDRESS VERIFIED</span>'
      : '<span class="status-pill yellow" style="padding:3px 9px;font-size:10.5px">UNVERIFIED</span>';

    const linksHtml = (p.links || []).length
      ? '<div class="social-row">' + p.links.map(l => {
          const plat = esc(l.platform || 'Link');
          const lbl = (l.label && l.label.trim()) ? `${plat} · ${esc(l.label)}` : plat;
          let url;
          try { url = new URL(l.url); } catch { return lbl; }
          if(url.protocol !== 'https:' || !url.hostname || url.username || url.password) return lbl;
          return `<a title="External site outside Nym" class="social-link" href="${esc(url.href)}" target="_blank" rel="noreferrer"><span class="check">✓</span>${lbl}<span style="opacity:.5">↗</span></a>`;
        }).join('') + '</div>'
      : '<div style="font-size:12px;color:var(--text-3);margin-top:10px">No verified social links listed.</div>';

    profileHtml = `
      <div class="profile-card">
        <div class="profile-head">
          <div class="avatar">${esc(initials)}</div>
          <div style="flex:1;min-width:0">
            <div style="display:flex;align-items:center;gap:8px;flex-wrap:wrap">
              <span class="profile-name">${esc(display)}</span>
              ${badge}
            </div>
            <div class="profile-user">@${esc(p.username)}</div>
          </div>
        </div>
        ${p.bio ? `<div class="profile-bio">${esc(p.bio)}</div>` : ''}
        <div class="profile-meta">
          ${p.location ? `<span>LOCATION: ${esc(p.location)}</span>` : ''}
          ${p.last_verified_at ? `<span>VERIFIED: ${esc(p.last_verified_at.slice(0, 10))}</span>` : ''}
        </div>
        ${linksHtml}
      </div>`;
  } else if (d.profile.state === 'not_found') {
    profileHtml = `<div class="banner info"><div>No public Zcash.me profile found for <strong>@${esc(d.name)}</strong> (HTTP 404). Verify the ZNS address out-of-band before sending.</div></div>`;
  } else {
    profileHtml = `<div class="banner warn"><div>Zcash.me lookup unavailable: ${esc(d.profile.reason)}</div></div>`;
  }

  const warnHtml = d.network_warning
    ? `<div class="banner warn"><svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3Z"/><path d="M12 9v4"/><path d="M12 17h.01"/></svg><div><strong>Network Notice:</strong> ${esc(d.network_warning)}</div></div>`
    : '';

  document.getElementById('previewArea').innerHTML = `
    <div class="card-anim">
      <div class="preview-header">
        <div>
          <div class="handle-title"><span class="at">@</span>${esc(d.name)}</div>
          <div class="latency-tag">ZNS ${esc(d.network)} · resolved in ${esc(d.elapsed_ms)} ms</div>
        </div>
        <span class="status-pill mint" style="font-size:10.5px">POST:${esc(d.zns_routing)} · GET:${esc(d.profile_routing)}</span>
      </div>
      <div class="kv-box">
        <div class="k">ZNS Address</div><div class="v">${esc(d.zns_record.address)}</div>
        <div class="k">Registry TxID</div><div class="v">${esc(d.zns_record.txid)}</div>
        <div class="k">Height / Exp</div><div class="v">${esc(d.zns_record.height)} · ${esc(d.zns_record.expires_at)}</div>
      </div>
      ${profileHtml}
      ${warnHtml}
    </div>`;
}

async function resolveRecipient() {
  const name = document.getElementById('znsName').value.trim();
  if (!name) return showBanner('sendFeedback', 'err', 'Enter a ZNS handle first.');
  const btn = document.getElementById('verifyBtn');
  btn.disabled = true;
  nymBusy = true;
  setMixnetVisual('busy');
  document.getElementById('sendFeedback').innerHTML = '';
  if(document.getElementById('declineBtn')) { nymBusy=false; btn.disabled=false; return toast('Decline the current proposal first'); }
  startShimmer('previewArea', 'ROUTING ZNS POST + ZCASH.ME GET OVER NYM…');
  try {
    const d = await api('POST', '/api/zns/resolve', { name });
    renderPreview(d);
    toast(`Name resolved @${d.name} over Nym (${d.elapsed_ms} ms)`);
  } catch (e) {
    stopShimmer('previewArea');
    document.getElementById('previewBadge').textContent = 'REFUSED / ERROR';
    document.getElementById('previewBadge').style.color = 'var(--coral)';
    document.getElementById('previewArea').innerHTML = '';
    showBanner('sendFeedback', 'err', e.message);
  } finally {
    nymBusy = false;
    btn.disabled = false;
    refreshStatus();
  }
}

async function proposeSend() {
  const name = document.getElementById('znsName').value.trim();
  const amount_zats = Number(document.getElementById('amountZats').value);
  const memo = document.getElementById('memoText').value.trim() || null;
  if (!name) return showBanner('sendFeedback', 'err', 'Enter a ZNS handle first.');
  if (!Number.isSafeInteger(amount_zats) || amount_zats <= 0) return showBanner('sendFeedback', 'err', 'Enter a positive amount in zatoshis.');

  if(document.getElementById('declineBtn')) return toast('Decline the current proposal first');
  const btn = document.getElementById('proposeBtn');
  btn.disabled = true;
  nymBusy = true;
  setMixnetVisual('busy');
  document.getElementById('sendFeedback').innerHTML = '';
  startShimmer('proposalArea', 'RESOLVING VIA NYM & CONSTRUCTING PROPOSAL…');
  try {
    const d = await api('POST', '/api/zns/propose', { name, amount_zats, memo });
    stopShimmer('proposalArea');
    renderPreview(d.preview);
    document.getElementById('proposalArea').innerHTML = `
      <div class="confirm-panel">
        <div class="eyebrow" style="color:var(--yellow)"><span>Pending Shielded Proposal</span><span class="mono">AWAITING CONSENT</span></div>
        <div class="kv-box" style="margin-top:10px">
          <div class="k">Target</div><div class="v">@${esc(d.proposal.name)} (${esc(d.proposal.address)})</div>
          <div class="k">Amount</div><div class="v">${esc(d.proposal.amount_zats)} zats (${fmtTaz(d.proposal.amount_zats)} TAZ)</div>
          <div class="k">Memo</div><div class="v">${esc(d.proposal.memo || "—")}</div>
          <div class="k">Network Fee</div><div class="v">${esc(d.proposal.fee_zats)} zats</div>
          <div class="k">Total Spend</div><div class="v">${esc(d.total_zats)} zats</div>
        </div>
        <div class="actions" style="margin-top:14px">
          <button id="confirmBtn" data-id="${esc(d.proposal.id)}" class="mint" data-action="confirmSend">Confirm &amp; Broadcast via Nym</button>
          <button id="declineBtn" data-id="${esc(d.proposal.id)}" class="danger" data-action="declineSend">Decline &amp; Cancel</button>
        </div>
      </div>`;
    await refreshStatus();
  } catch (e) {
    stopShimmer('proposalArea');
    document.getElementById('proposalArea').innerHTML = '';
    showBanner('sendFeedback', 'err', e.message);
  } finally {
    nymBusy = false;
    btn.disabled = false;
    refreshStatus();
  }
}

async function confirmSend() {
  const btn = document.getElementById('confirmBtn');
  btn.disabled = true;
  btn.textContent = 'Broadcasting via Nym…';
  nymBusy = true;
  setMixnetVisual('busy');
  try {
    const d = await api('POST', '/api/zns/confirm',{id:btn.dataset.id});
    document.getElementById('proposalArea').innerHTML = '';
    showBanner('sendFeedback', 'ok', 'Broadcast via ' + d.routing + ' · TxID: ' + (d.txids || []).join(', '));
    toast('Broadcast via ' + d.routing);
    await refreshStatus();
  } catch (e) {
    showBanner('sendFeedback', 'err', e.message);
    document.getElementById('proposalArea').replaceChildren();
  } finally {
    nymBusy = false;
    refreshStatus();
  }
}

async function declineSend() {
  await api('POST', '/api/zns/decline',{id:document.getElementById('declineBtn').dataset.id});
  document.getElementById('proposalArea').innerHTML = '';
  showBanner('sendFeedback', 'info', 'Proposal declined and cleared — nothing was broadcast.');
  toast('Proposal declined');
  await refreshStatus();
}

async function runReverseLookup() {
  const address = document.getElementById('reverseInput').value.trim();
  if (!address) return;
  const btn = document.getElementById('reverseBtn');
  btn.disabled = true;
  nymBusy = true;
  setMixnetVisual('busy');
  startShimmer('reverseResult', 'SENDING REVERSE_LOOKUP POST VIA NYM…');
  try {
    const d = await api('POST', '/api/zns/reverse', { address });
    stopShimmer('reverseResult');
    if (!d.names.length) {
      showBanner('reverseResult', 'info', `No active ZNS names registered for this address (${d.routing} · ${d.elapsed_ms} ms).`);
    } else {
      const tags = d.names.map(r => `<span class="zns-badge">@${esc(r.name)} <span style="opacity:.6">h:${esc(r.height)}</span></span>`).join(' ');
      document.getElementById('reverseResult').innerHTML = `
        <div class="banner ok" style="flex-direction:column;gap:8px">
          <div>Resolved via <strong>${esc(d.routing)}</strong> in <code>${esc(d.elapsed_ms)} ms</code></div>
          <div style="display:flex;gap:7px;flex-wrap:wrap">${tags}</div>
        </div>`;
    }
    await refreshStatus();
  } catch (e) {
    stopShimmer('reverseResult');
    showBanner('reverseResult', 'err', e.message);
  } finally {
    nymBusy = false;
    btn.disabled = false;
    refreshStatus();
  }
}

async function loadHistory() {
  const btn = document.getElementById('refreshHistBtn');
  btn.disabled = true;
  const area = document.getElementById('historyArea');
  try {
    const d = await api('POST', '/api/zns/history');
    if (!d.transfers.length) {
      area.innerHTML = `<div class="empty-state" style="margin-top:14px">
        <div style="color:var(--text);font-weight:700;margin-bottom:4px">No transfers recorded yet</div>
        Fund your unified Testnet address from a faucet above, click <strong>Sync</strong>, and send a payment to see live Nym reverse-lookup tags here.
      </div>`;
      return;
    }
    area.innerHTML = `
      <div style="margin-top:12px;font-size:11.5px;color:var(--text-3);font-family:var(--mono)">
        ROUTING: ${esc(d.routing)} · CACHE: ${esc(d.cache_entries)} ADDRS · ${esc(d.elapsed_ms)} MS
      </div>
      <div class="tx-list">` + d.transfers.map((t, idx) => {
        const badges = (t.zns_names || []).length
          ? t.zns_names.map(n => `<span class="zns-badge">@${esc(n)}</span>`).join(' ')
          : (t.zns_error
              ? `<span class="status-pill coral" style="padding:3px 9px;font-size:10.5px">lookup error: ${esc(t.zns_error)}</span>`
              : `<span style="font-size:11.5px;color:var(--text-3);font-family:var(--mono)">${esc(t.zns_note || 'no ZNS name')}</span>`);
        const memos = (t.memos || []).length
          ? `<div style="margin-top:8px;font-size:12px;color:var(--text-2)">Memo: <code>${esc(t.memos.join(' | '))}</code></div>`
          : '';
        const delay = Math.min(idx * 45, 270);
        return `
          <div class="tx-card" style="animation-delay:${delay}ms">
            <div class="tx-top">
              <div class="tx-kind">
                <span class="chain-tag">${esc(t.kind)}</span>
                <span>${fmtTaz(t.value_zats)} TAZ</span>
                <span style="font-size:12px;color:var(--text-3);font-weight:500">(${esc(t.status)})</span>
              </div>
              <div style="display:flex;gap:6px;flex-wrap:wrap">${badges}</div>
            </div>
            <div class="kv-box" style="margin-top:10px">
              <div class="k">TxID</div><div class="v">${esc(t.txid)}</div>
              ${t.recipient_address ? `<div class="k">Counterparty</div><div class="v">${esc(t.recipient_address)}</div>` : ''}
            </div>
            ${memos}
          </div>`;
      }).join('') + '</div>';
    await refreshStatus();
  } catch (e) {
    showBanner('historyArea', 'err', e.message);
  } finally {
    btn.disabled = false;
  }
}

async function verifyResolver() {
  const btn = document.getElementById('znsVerifyBtn');
  btn.disabled = true;
  nymBusy = true;
  setMixnetVisual('busy');
  startShimmer('verifyResult', 'SENDING JSON-RPC STATUS POST OVER NYM…');
  try {
    const d = await api('POST', '/api/zns/verify');
    stopShimmer('verifyResult');
    document.getElementById('verifyResult').innerHTML = `
      <div class="banner ok">
        <svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2"><path d="M22 11.08V12a10 10 0 1 1-5.93-9.14"/><path d="m9 11 3 3L22 4"/></svg>
        <div>
          <strong>ZNS Testnet Registry Verified</strong> · <code>${esc(d.routing)}</code> · <code>${esc(d.elapsed_ms)} ms</code><br/>
          Synced: <code>${esc(d.synced)}</code> · Height: <code>${esc(d.synced_height)}</code><br/>
          Pinned Viewing Key: <code style="word-break:break-all">${esc(d.viewing_key.slice(0, 56))}…</code>
        </div>
      </div>`;
    toast('ZNS viewing key verified over Nym');
  } catch (e) {
    stopShimmer('verifyResult');
    showBanner('verifyResult', 'err', e.message);
  } finally {
    nymBusy = false;
    btn.disabled = false;
    refreshStatus();
  }
}

window.addEventListener('resize', () => {
  const active = document.querySelector('.seg-btn.active');
  if (active) updateIndicator(active, false);
});

requestAnimationFrame(() => updateIndicator(document.querySelector('.seg-btn.active'), false));
updateTazPreview();
refreshStatus();
setInterval(refreshStatus, 3000);
