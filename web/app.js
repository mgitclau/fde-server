'use strict';
/* FDE Recorder admin UI — core: helpers, API client, shared state, overlays, router, auth pages, event wiring.
   Pages are in pages.js (overview, device, alerts, uploads, events, server), settings.js and accounts.js.
   No build step, no external resources; CSP forbids inline scripts, so all events go through data-act delegation. */

/* ---------- helpers ---------- */
const $ = (s, el = document) => el.querySelector(s);
const $$ = (s, el = document) => Array.from(el.querySelectorAll(s));
const esc = s => s == null ? '' : String(s).replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const clone = x => JSON.parse(JSON.stringify(x));
const nf = x => Number(x).toLocaleString('en-US');
const pad2 = n => String(n).padStart(2, '0');
const MB = 1048576, GB = 1073741824;           // the server counts bytes; the UI shows MB/GB in powers of 1024
function fmtSize(b) {
  if (b == null) return '—';
  if (b === 0) return '0 MB';
  if (b < MB) return b < 1024 ? nf(b) + ' B' : Math.round(b / 1024) + ' KB';
  if (b < GB) return nf(Math.round(b / MB)) + ' MB';
  if (b < 1024 * GB) { const g = b / GB; return (g < 10 ? g.toFixed(2) : g < 100 ? g.toFixed(1) : nf(Math.round(g))) + ' GB'; }
  return (b / 1024 / GB).toFixed(2) + ' TB';
}
const fmtMBv = mb => mb == null ? '—' : nf(Math.round(mb)) + ' MB';
function cmpVer(a, b) {
  const x = String(a || '').split(/[.+-]/).map(n => parseInt(n, 10) || 0), y = String(b || '').split(/[.+-]/).map(n => parseInt(n, 10) || 0);
  for (let i = 0; i < Math.max(x.length, y.length); i++) { const d = (x[i] || 0) - (y[i] || 0); if (d) return d < 0 ? -1 : 1; }
  return 0;
}
const byLabel = (a, b) => String(a.label || '').localeCompare(String(b.label || ''), 'en', { numeric: true });

/* ---------- shared state ---------- */
const S = {
  me: null,          // GET /me
  isPlat: false,
  tz: 480,           // display_utc_offset_min (platform time zone); never the browser's zone
  skew: 0,           // server clock − browser clock (seconds)
  dataAt: null,      // server `now` of the latest data
  ov: null, ovAt: 0, // last GET /overview
  co: {},            // company id → {id, name, short, region, utc_offset_min}
  dev: {},           // device id → DeviceSummary (from the overview)
  page: null, arg: null,
  returnTo: null,
  server: null,      // GET /server (cached)
};
const PAGES = Object.create(null);   // page → async render(arg, live)
const POLL = Object.create(null);    // page → async refresh() every 30 s
const RESETS = [];                   // run when the logged-in user changes
const ACT = Object.create(null), SUBMIT = Object.create(null), CHANGE = [], INPUT = [];

/* ---------- time (always the platform zone or a company's zone) ---------- */
const WD = '日一二三四五六';
const nowU = () => Math.floor(Date.now() / 1000 + S.skew);
function noteNow(n) { S.skew = n - Date.now() / 1000; S.dataAt = n; updateClock(); }
function tparts(t, off = S.tz) {
  const d = new Date((t + off * 60) * 1000);
  return { y: d.getUTCFullYear(), mo: d.getUTCMonth() + 1, d: d.getUTCDate(), h: d.getUTCHours(), mi: d.getUTCMinutes(), wd: d.getUTCDay(), day: Math.floor((t + off * 60) / 86400) };
}
const hm = (t, off = S.tz) => { const p = tparts(t, off); return pad2(p.h) + ':' + pad2(p.mi); };
const md = (t, off = S.tz) => { const p = tparts(t, off); return pad2(p.mo) + '/' + pad2(p.d); };
const ymd = (t, off = S.tz) => { const p = tparts(t, off); return `${p.y}-${pad2(p.mo)}-${pad2(p.d)}`; };
const mdw = (t, off = S.tz) => { const p = tparts(t, off); return `${pad2(p.mo)}/${pad2(p.d)}（${WD[p.wd]}）`; };
const dayStart = (t = nowU(), off = S.tz) => Math.floor((t + off * 60) / 86400) * 86400 - off * 60;
const isToday = t => t != null && t >= dayStart() && t < dayStart() + 86400;
const minOfDay = (t, off = S.tz) => { const p = tparts(t, off); return p.h * 60 + p.mi; };
/* "15:42", "昨天 09:03", "明天 12:00", "週三 10:05", "上週五 17:31", "11/20 08:00", "2025/11/20 08:00" */
function when(t, off = S.tz) {
  if (t == null) return '—';
  const p = tparts(t, off), n = tparts(nowU(), off), time = pad2(p.h) + ':' + pad2(p.mi), diff = n.day - p.day;
  if (diff === 0) return time;
  if (diff === 1) return '昨天 ' + time;
  if (diff === -1) return '明天 ' + time;
  const mon = x => x.day - ((x.wd + 6) % 7);
  if (diff > 0 && diff < 14) {
    if (mon(p) === mon(n)) return `週${WD[p.wd]} ${time}`;
    if (mon(n) - mon(p) === 7) return `上週${WD[p.wd]} ${time}`;
  }
  if (p.y === n.y) return `${pad2(p.mo)}/${pad2(p.d)} ${time}`;
  return `${p.y}/${pad2(p.mo)}/${pad2(p.d)} ${time}`;
}
const fullTime = (t, off = S.tz) => { const p = tparts(t, off); return `${p.y}-${pad2(p.mo)}-${pad2(p.d)}（${WD[p.wd]}）${pad2(p.h)}:${pad2(p.mi)}`; };
const dateOnly = t => t == null ? '—' : ymd(t);
function tzName(off) {
  if (off === 480) return '台北時間';
  if (off === 540) return '日本時間';
  const a = Math.abs(off);
  return `UTC${off < 0 ? '−' : '+'}${Math.floor(a / 60)}${a % 60 ? ':' + pad2(a % 60) : ''}`;
}
/* company-local time next to a platform time, like the demo's 「（當地 12:00）」 */
const localSuffix = (t, coOff) => t != null && coOff != null && coOff !== S.tz ? `（當地 ${hm(t, coOff)}）` : '';
function dur(sec) {
  const m = Math.max(0, Math.round(sec / 60));
  if (m < 60) return m + ' 分鐘';
  const h = Math.floor(m / 60);
  if (h < 48) return `${h} 小時${m % 60 ? ' ' + (m % 60) + ' 分' : ''}`;
  return Math.floor(h / 24) + ' 天';
}
function ago(t) {
  const s = Math.max(0, nowU() - t);
  if (s < 60) return s + ' 秒前';
  if (s < 3600) return Math.floor(s / 60) + ' 分鐘前';
  if (s < 86400) return Math.floor(s / 3600) + ' 小時前';
  return when(t);
}
function updateClock() {
  const el = $('#clock'); if (!el) return;
  el.textContent = `資料更新於 ${fullTime(S.dataAt != null ? S.dataAt : nowU())} · ${tzName(S.tz)}`;
}
function setLive(ok) { const d = $('#liveDot'); if (d) { d.classList.toggle('stale', !ok); d.title = ok ? '' : '最近一次自動更新失敗，稍後會再試'; } }

/* ---------- API ---------- */
class ApiError extends Error {
  constructor(status, code, message, data) { super(message); this.status = status; this.code = code; this.data = data; }
}
const ERRMSG = {
  network: '連不上伺服器，請確認網路後再試一次。',
  login_required: '請先登入。', forbidden: '你沒有權限做這件事。', not_found: '找不到這筆資料。',
  csrf: '請重新整理頁面再試一次。', device_offline: '這台電腦現在不在線，開機後才收得到指令。',
  rate_limited: '操作太頻繁了，請稍後再試。', bad_credentials: '帳號或密碼不正確。',
};
async function api(path, opts = {}) {
  const method = opts.method || 'GET';
  const init = { method, credentials: 'same-origin', cache: 'no-store', headers: { Accept: 'application/json' } };
  if (method !== 'GET') init.headers['X-FDE-Admin'] = '1';
  if (opts.body !== undefined) { init.headers['Content-Type'] = 'application/json'; init.body = JSON.stringify(opts.body); }
  let res;
  try { res = await fetch('/api/admin' + path, init); }
  catch (e) { throw new ApiError(0, 'network', ERRMSG.network); }
  const txt = await res.text();
  let data = null;
  if (txt) { try { data = JSON.parse(txt); } catch (e) { data = null; } }
  if (res.ok) { if (data && typeof data.now === 'number') noteNow(data.now); return data; }
  const code = (data && data.error) || 'http_' + res.status;
  const msg = (data && data.message) || ERRMSG[code] || `伺服器回應錯誤（HTTP ${res.status}）`;
  if (res.status === 401 && !opts.noAuthRedirect && code !== 'bad_credentials') onLoggedOut();
  else if (res.status === 403 && code === 'password_change_required') onMustChange();
  throw new ApiError(res.status, code, msg, data);
}
const isRedirectErr = e => e && (e.status === 401 || e.code === 'password_change_required');

function onLoggedOut() {
  const { p } = parseHash();
  if (!['login', 'setup', 'password'].includes(p)) S.returnTo = location.hash.slice(1) || null;
  if (S.me) resetState();
  S.me = null;
  if (p !== 'login') location.hash = 'login';
}
function onMustChange() { if (S.me) S.me.user.must_change_password = true; if (parseHash().p !== 'password') location.hash = 'password'; }
function resetState() {
  S.ov = null; S.ovAt = 0; S.co = {}; S.dev = {}; S.server = null; S.dataAt = null;
  for (const f of RESETS) f();
}

/* ---------- me / overview cache ---------- */
async function loadMe() {
  try { setMe(await api('/me')); return true; }
  catch (e) { if (!isRedirectErr(e)) showFatal(e); return false; }
}
function setMe(me) {
  const fresh = !S.me || S.me.user.id !== me.user.id;
  if (fresh) resetState();
  S.me = me;
  // company names, time-zone note and the server clock come from /overview; fetch it once in the background
  if (fresh && !me.user.must_change_password) setTimeout(() => ensureOverview().catch(() => null), 0);
  S.isPlat = me.user.role === 'platform';
  S.tz = me.server && typeof me.server.display_utc_offset_min === 'number' ? me.server.display_utc_offset_min : 480;
  setBadge(me.open_alerts);
  renderUser();
  updateClock();
  $('#verFoot').textContent = me.server && me.server.version ? ` · v${me.server.version}` : '';
}
async function ensureOverview(maxAge = 60) {
  if (!S.ov || Date.now() - S.ovAt > maxAge * 1000) setOverview(await api('/overview'));
  return S.ov;
}
function setOverview(d) {
  S.ov = d; S.ovAt = Date.now();
  if (typeof d.display_utc_offset_min === 'number') S.tz = d.display_utc_offset_min;
  S.co = {}; for (const c of d.companies || []) S.co[c.id] = c;
  S.dev = {}; for (const x of d.devices || []) S.dev[x.id] = x;
  renderUser(); renderTzNote();
}
function mergeCompanies(list) { for (const c of list || []) S.co[c.id] = Object.assign({}, S.co[c.id], c); }
const companies = () => Object.values(S.co).sort((a, b) => a.id - b.id);
const coShort = id => id == null ? '後台' : S.co[id] ? S.co[id].short || S.co[id].name : `公司 #${id}`;
const coName = id => S.co[id] ? S.co[id].name || S.co[id].short : '';
const coOff = id => S.co[id] && typeof S.co[id].utc_offset_min === 'number' ? S.co[id].utc_offset_min : S.tz;
const REGION = { TW: '台灣', JP: '日本' };
function renderUser() {
  if (!S.me) return;
  const u = S.me.user;
  const roleTxt = S.isPlat ? '平台管理員' : `${u.company_name || coName(u.company_id) || '公司'}管理員`;
  $('#userName').innerHTML = `<b>${esc(u.display_name || u.username)}</b> · ${esc(roleTxt)}`;
  $('#brandSub').textContent = S.isPlat ? '平台管理' : (S.co[u.company_id] ? S.co[u.company_id].short : '公司管理');
}
function renderTzNote() {
  const extra = [], seen = new Set();
  for (const c of companies()) {
    const off = c.utc_offset_min;
    if (typeof off !== 'number' || off === S.tz || seen.has(off)) continue;
    seen.add(off);
    const h = (off - S.tz) / 60, hTxt = Number.isInteger(h) ? Math.abs(h) : Math.abs(h).toFixed(1);
    extra.push(`${REGION[c.region] || c.name}當地時間要再${h > 0 ? '加' : '減'} ${hTxt} 小時`);
  }
  $('#tzNote').textContent = `時間一律為${tzName(S.tz)}${extra.length ? `（${extra.join('；')}）` : ''}。`;
}
function setBadge(n) { const b = $('#navBadge'); if (!b) return; n = Number(n) || 0; b.textContent = n > 99 ? '99+' : n; b.hidden = !n; }

/* ---------- shared renderers (same look as the demo) ---------- */
const CHECKS = [['perm', '權限'], ['input', '鍵鼠'], ['shot', '截圖'], ['app', '應用識別'], ['url', '網址'], ['file', '文件']];
const ST = { good: ['✓', '正常'], warn: ['!', '注意'], crit: ['✕', '異常'], idle: ['–', '閒置'] };
const SEGN = { active: '使用中', idle: '閒置', off: '關機／軟體未執行', lost: '失聯' };
const UNIT = { input: ' 次', shot: ' 張', app: ' 次切換', url: ' 筆', file: ' 個版本' };
const EVT = { power: ['開關機', 'idle'], lost: ['失聯', 'crit'], perm: ['權限', 'crit'], password: ['密碼退出', 'warn'], error: ['異常', 'crit'], upload: ['上傳', 'info'], setting: ['設定', 'info'], key: ['金鑰', 'info'], alert: ['告警', 'warn'] };
const evtPill = type => { const e = EVT[type] || [type, 'idle']; return `<span class="pill ${e[1]} nodot">${esc(e[0])}</span>`; };
const osShort = d => d.os_family === 'macos' ? 'Mac' : d.os_family === 'windows' ? 'Win' : '—';
const osLong = d => d.os_family === 'macos' ? 'Mac' : d.os_family === 'windows' ? 'Windows' : '—';
const LOST_LIKE = new Set(['key_revoked', 'unbound', 'company_disabled']);

function offText(d) {
  switch (d.off_reason) {
    case 'shutdown': return d.last_heartbeat_at != null && d.last_heartbeat_at < dayStart() ? '今天未開機' : '正常關機';
    case 'never': return '尚未連線';
    case 'key_revoked': return '金鑰已停用';
    case 'unbound': return '金鑰已解綁';
    case 'company_disabled': return '公司帳號已停用';
    default: return '關機';
  }
}
function statePill(d) {
  if (d.state === 'lost') return '<span class="pill crit">失聯</span>';
  if (d.state === 'off') return `<span class="pill idle">${offText(d)}</span>`;
  if (d.state === 'online') return `<span class="pill good">在線・${d.activity === 'idle' ? '閒置' : '使用中'}</span>`;
  return '<span class="pill idle">不明</span>';
}
function stateSub(d) {
  const lhb = d.last_heartbeat_at;
  if (d.state === 'online') {
    let s = lhb != null ? '心跳 ' + ago(lhb) : '';
    if (d.activity === 'idle' && d.state_since) s += ` · 閒置 ${dur(nowU() - d.state_since)}`;
    if (d.paused) s += ' · 已暫停錄製';
    return s;
  }
  if (d.state === 'lost') return lhb != null ? `${when(lhb)} 後沒有心跳` : '沒有心跳';
  switch (d.off_reason) {
    case 'shutdown': return lhb == null ? '' : isToday(lhb) ? `${hm(lhb)} 送出關機通知` : `${when(lhb)} 正常關機`;
    case 'never': return '還沒收到第一次心跳';
    case 'key_revoked': return '停用中，不再記錄和上傳';
    case 'unbound': return d.detached_at ? `${when(d.detached_at)} 解綁，不再記錄` : '已解綁，不再記錄';
    case 'company_disabled': return '公司帳號停用中，不再記錄';
  }
  return lhb != null ? `最後心跳 ${when(lhb)}` : '';
}
function lightInfo(d, k) {
  const L = (d.lights && d.lights[k]) || { status: 'idle', last_ok: null, count: null, reason: '沒有資料。' };
  const s = ST[L.status] ? L.status : 'idle';
  const label = s === 'idle' ? (d.state === 'online' ? '閒置' : '無資料') : ST[s][1];
  let cnt;
  if (k === 'perm') cnt = d.os_family === 'windows' ? '不需授權' : L.count == null ? '—' : `${L.count}／3 項`;
  else cnt = L.count == null ? '—' : nf(L.count) + UNIT[k];
  const last = L.last_ok == null ? '—' : when(L.last_ok);
  return { s, label, cnt, last, why: L.reason || '' };
}
function light(d, k, name) {
  const i = lightInfo(d, k);
  const tip = `${name}：${i.label}\n最後成功 ${i.last} · 最近 1 小時 ${i.cnt}\n${i.why}`;
  return `<span class="lt ${i.s}" tabindex="0" role="img" aria-label="${esc(name + '：' + i.label)}" data-tip="${esc(tip)}">${ST[i.s][0]}</span>`;
}
function strip(segs, tall, now = nowU()) {
  const ds = dayStart(now), H = t => Math.min(24, Math.max(0, (t - ds) / 3600));
  let h = `<div class="strip${tall ? ' tall' : ''}">`;
  for (const sg of segs || []) {
    const [a, b, s] = sg, x = H(a), y = H(b);
    if (!(y > x)) continue;
    const end = b >= now - 90 ? '現在' : hm(b);
    h += `<span class="sg ${esc(s)}" style="left:${(x / 24 * 100).toFixed(3)}%;width:${((y - x) / 24 * 100).toFixed(3)}%" data-tip="${hm(Math.max(a, ds))}–${end}　${esc(SEGN[s] || s)}"></span>`;
  }
  return h + `<span class="nowm" style="left:${(H(now) / 24 * 100).toFixed(3)}%" data-tip="現在 ${hm(now)}"></span></div>`;
}
const backlogCell = d => d.backlog_mb == null ? '<span class="muted">—</span>'
  : d.backlog_mb > (d.backlog_threshold_mb || 500) ? `<span class="pill warn">${fmtMBv(d.backlog_mb)}</span>` : fmtMBv(d.backlog_mb);
function verCell(d, latest) {
  if (!d.app_version) return '<span class="muted">—</span>';
  return !latest || cmpVer(d.app_version, latest) >= 0 ? `<span class="muted">${esc(d.app_version)}</span>` : `<span class="pill warn">${esc(d.app_version)} 舊版</span>`;
}
const SEG_LEGEND = '<span class="k"><i style="background:var(--seg-active)"></i>使用中</span><span class="k"><i style="background:var(--seg-idle)"></i>閒置</span><span class="k"><i style="background:var(--seg-off)"></i>關機／軟體未執行</span><span class="k"><i style="background:var(--seg-lost)"></i>失聯</span>';
const loadingHtml = (t = '載入中…') => `<div class="loading">${esc(t)}</div>`;
function pageError(page, e) {
  if (isRedirectErr(e)) return;
  const sec = $('#page-' + page); if (!sec) return;
  sec.innerHTML = `<div class="card err-card"><h2>資料載入失敗</h2><p>${esc(e && e.message ? e.message : String(e))}</p><button class="btn" data-act="retry">再試一次</button></div>`;
}

/* ---------- overlays (tooltip, toast, modal, confirm) ---------- */
const tip = () => $('#tip');
function hideTip() { const t = tip(); if (t) t.hidden = true; }
function placeTip(x, y) {
  const t = tip(), r = t.getBoundingClientRect();
  let l = x + 14, tp = y + 14;
  if (l + r.width > innerWidth - 8) l = Math.max(8, x - r.width - 14);
  if (tp + r.height > innerHeight - 8) tp = Math.max(8, y - r.height - 14);
  t.style.left = l + 'px'; t.style.top = tp + 'px';
}
function showTip(el, x, y) { const t = tip(); t.textContent = el.dataset.tip; t.hidden = false; placeTip(x, y); }
let toastTimer;
function toast(msg, ms = 4200) { const el = $('#toast'); el.textContent = msg; el.hidden = false; clearTimeout(toastTimer); toastTimer = setTimeout(() => { el.hidden = true; }, ms); }
const toastErr = e => toast(e && e.message ? e.message : '操作失敗，請再試一次。', 6000);
let modalSticky = false, pending = null;
/* sticky: one-time secrets — only the explicit button closes it (no backdrop click / Esc) */
function modal(html, opts = {}) {
  modalSticky = !!opts.sticky;
  $('#dlg').innerHTML = html; $('#modal').hidden = false; hideTip();
  const f = opts.focus ? $(opts.focus, $('#dlg')) : ($('#dlg input:not([type=hidden])') || $('#dlg .btn.primary') || $('#dlg .btn'));
  if (f) f.focus();
}
function closeModal() { $('#modal').hidden = true; $('#dlg').innerHTML = ''; pending = null; modalSticky = false; }
function confirmBox(title, body, okLabel, fn, opts = {}) {
  modal(`<h2>${title}</h2><p style="color:var(--ink-2);margin:0;line-height:1.65">${body}</p><div class="mfoot"><button class="btn" data-act="close-modal">取消</button><button class="btn ${opts.danger === false ? 'primary' : 'danger'}" data-act="confirm">${okLabel}</button></div>`, { focus: '[data-act=confirm]' });
  pending = fn;
}
/* busy state for a button while a request runs */
async function busy(btn, fn) {
  if (btn) btn.disabled = true;
  try { return await fn(); } finally { if (btn && btn.isConnected) btn.disabled = false; }
}
async function copyText(text, btn) {
  try {
    if (!navigator.clipboard || !window.isSecureContext) throw new Error('no clipboard');
    await navigator.clipboard.writeText(text);
    toast('已複製');
  } catch (e) {
    // fallback: select the text so the user can press Ctrl+C / ⌘C
    const box = btn && btn.parentElement && btn.parentElement.querySelector('kbd, .mono, code');
    if (box) {
      const r = document.createRange(); r.selectNodeContents(box);
      const sel = getSelection(); sel.removeAllRanges(); sel.addRange(r);
      try { if (document.execCommand('copy')) { toast('已複製'); return; } } catch (e2) { /* ignore */ }
    }
    toast('瀏覽器不讓自動複製，已幫你選取文字，請按 Ctrl+C（Mac：⌘C）複製。', 6000);
  }
}
/* a box with a one-time secret / link and a copy button */
const codeBox = (text, label = '複製') => `<div class="code"><kbd>${esc(text)}</kbd><button class="btn sm" data-act="copy" data-v="${esc(text)}">${label}</button></div>`;

/* ---------- router ---------- */
const TITLES = {
  overview: ['裝置總覽', '每台電腦在不在線、每一項有沒有正常記錄'],
  device: ['電腦詳情', ''],
  alerts: ['告警', '需要有人處理的問題，以及什麼情況要告警'],
  uploads: ['上傳量', '各台電腦傳到伺服器的資料量'],
  settings: ['遠端設定', '在後台改，電腦下一次心跳時自動套用'],
  events: ['事件紀錄', '開關機、失聯、權限、密碼退出、設定變更、金鑰，全部留底'],
  accounts: ['帳號與金鑰', '每家公司一個帳號；公司裡一台電腦一把金鑰'],
  server: ['伺服器資訊', '版本、連線位址、憑證指紋、硬碟空間和上傳資料保留'],
};
function parseHash() {
  const raw = location.hash.replace(/^#/, '') || 'overview';
  const i = raw.indexOf('/');
  const p = i < 0 ? raw : raw.slice(0, i);
  let arg = i < 0 ? null : raw.slice(i + 1);
  if (arg != null) { try { arg = decodeURIComponent(arg); } catch (e) { /* keep raw */ } }
  return { p, arg };
}
let routeSeq = 0;
async function route() {
  const seq = ++routeSeq, live = () => seq === routeSeq;
  const { p, arg } = parseHash();
  hideTip();
  if (p === 'setup') return renderSetup(arg || '', live);
  if (p === 'login') return renderLogin(live);
  if (!S.me) { const ok = await loadMe(); if (!ok || !live()) return; }
  if (p === 'password') return renderPassword(live);
  if (S.me.user.must_change_password) { go('password'); return; }
  const page = PAGES[p] ? p : 'overview';
  if (page !== p) { history.replaceState(null, '', '#overview'); }
  showApp();
  S.page = page; S.arg = arg;
  for (const k of Object.keys(TITLES)) { const sec = $('#page-' + k); if (sec) sec.hidden = k !== page; }
  $$('[data-p]').forEach(a => a.classList.toggle('on', a.dataset.p === (page === 'device' ? 'overview' : page)));
  $('#pageTitle').textContent = TITLES[page][0];
  $('#pageSub').textContent = TITLES[page][1];
  document.title = `${TITLES[page][0]} · FDE Recorder 管理後台`;
  try { await PAGES[page](arg, live); }
  catch (e) { if (live()) pageError(page, e); }
}
function go(hash) { if (location.hash.slice(1) === hash) route(); else location.hash = hash; }
function showApp() { $('#auth').hidden = true; $('#auth').innerHTML = ''; $('#app').hidden = false; }
function showAuth(html, title) {
  $('#app').hidden = true; closeModal();
  const a = $('#auth'); a.innerHTML = html; a.hidden = false;
  document.title = `${title} · FDE Recorder 管理後台`;
  const f = $('input', a); if (f) f.focus();
}
function showFatal(e) {
  showAuth(`<div class="auth-card">${AUTH_BRAND}<h1>連不上伺服器</h1><p class="sub muted">${esc(e && e.message ? e.message : String(e))}</p><button class="btn primary block" data-act="retry">再試一次</button></div>`, '連不上伺服器');
}

/* ---------- auth pages: #login, #setup/<token>, #password ---------- */
const AUTH_BRAND = '<div class="brand"><span class="logo">F</span><div><b>FDE Recorder</b><small>管理後台</small></div></div>';
async function renderLogin(live) {
  if (!S.me) {
    try { setMe(await api('/me', { noAuthRedirect: true })); } catch (e) { /* not logged in: show the form */ }
  }
  if (!live()) return;
  if (S.me) { go(S.me.user.must_change_password ? 'password' : (S.returnTo || 'overview')); S.returnTo = null; return; }
  showAuth(`<div class="auth-card">${AUTH_BRAND}
    <h1>登入</h1><p class="sub muted">平台管理員和各公司的管理員都從這裡登入。</p>
    <div class="errbox" id="authErr" hidden></div>
    <form id="fLogin" class="form" novalidate>
      <label>帳號<input name="username" autocomplete="username" autocapitalize="off" spellcheck="false" required maxlength="64"></label>
      <label>密碼<input name="password" type="password" autocomplete="current-password" required maxlength="256"></label>
      <button class="btn primary block" type="submit">登入</button>
    </form>
    <p class="auth-foot">忘記密碼？請聯絡平台管理員幫你重設。</p></div>`, '登入');
}
function authErr(msg) { const el = $('#authErr'); if (!el) return toast(msg); el.textContent = msg; el.hidden = !msg; }
SUBMIT.fLogin = async (f, fd) => {
  const username = String(fd.get('username') || '').trim(), password = String(fd.get('password') || '');
  if (!username || !password) return authErr('請輸入帳號和密碼。');
  const btn = $('button[type=submit]', f);
  await busy(btn, async () => {
    try {
      await api('/login', { method: 'POST', body: { username, password }, noAuthRedirect: true });
      S.me = null;
      if (!(await loadMe())) return;
      const to = S.me.user.must_change_password ? 'password' : (S.returnTo || 'overview');
      S.returnTo = null; go(to);
    } catch (e) {
      authErr(e.code === 'bad_credentials' ? '帳號或密碼不正確。' : e.message);
      const pw = $('input[name=password]', f); if (pw) { pw.value = ''; pw.focus(); }
    }
  });
};

async function renderSetup(token, live) {
  showAuth(`<div class="auth-card">${AUTH_BRAND}${loadingHtml()}</div>`, '設定密碼');
  let info;
  try { info = await api('/setup/' + encodeURIComponent(token), { noAuthRedirect: true }); }
  catch (e) {
    if (!live()) return;
    const gone = e.status === 404;
    showAuth(`<div class="auth-card">${AUTH_BRAND}<h1>${gone ? '這個連結已經失效' : '暫時打不開'}</h1>
      <p class="sub muted" style="line-height:1.7">${gone ? '設定密碼的連結只能用一次，而且 7 天內有效。請聯絡平台管理員重新產生一個。' : esc(e.message)}</p>
      <a class="btn block" href="#login">前往登入</a></div>`, '設定密碼');
    return;
  }
  if (!live()) return;
  const name = info.display_name || info.username || '';
  showAuth(`<div class="auth-card">${AUTH_BRAND}
    <h1>設定你的密碼</h1><p class="sub muted">設定好之後就會直接登入，之後用下面的帳號和這個密碼登入。</p>
    <div class="who-box"><span class="av">${esc(name.slice(0, 1) || '?')}</span><span><b>${esc(name)}</b><small>${esc(info.company_name || '平台管理員')} · 登入帳號 <span class="mono">${esc(info.username)}</span></small></span></div>
    <div class="errbox" id="authErr" hidden></div>
    <form id="fSetup" class="form" data-token="${esc(token)}" novalidate>
      <input type="text" name="username" value="${esc(info.username)}" autocomplete="username" hidden>
      <label>新密碼<span class="hint">至少 8 個字</span><input name="pw1" type="password" autocomplete="new-password" required minlength="8" maxlength="256"></label>
      <label>再輸入一次<input name="pw2" type="password" autocomplete="new-password" required minlength="8" maxlength="256"></label>
      <button class="btn primary block" type="submit">設定密碼並登入</button>
    </form></div>`, '設定密碼');
}
function checkNewPw(a, b) {
  if (a.length < 8) return '密碼至少要 8 個字。';
  if (a !== b) return '兩次輸入的密碼不一樣。';
  return '';
}
SUBMIT.fSetup = async (f, fd) => {
  const pw = String(fd.get('pw1') || ''), err = checkNewPw(pw, String(fd.get('pw2') || ''));
  if (err) return authErr(err);
  await busy($('button[type=submit]', f), async () => {
    try {
      await api('/setup/' + encodeURIComponent(f.dataset.token), { method: 'POST', body: { password: pw }, noAuthRedirect: true });
      S.me = null;
      if (!(await loadMe())) return;
      go('overview'); toast('密碼已設定，歡迎使用。');
    } catch (e) { authErr(e.status === 404 ? '這個連結已經失效，請聯絡平台管理員重新產生一個。' : e.message); }
  });
};

function renderPassword(live) {
  if (!live()) return;
  const forced = !!S.me.user.must_change_password;
  showAuth(`<div class="auth-card">${AUTH_BRAND}
    <h1>${forced ? '請先設定新密碼' : '修改密碼'}</h1>
    <p class="sub muted" style="line-height:1.65">${forced ? '你現在用的是一次性密碼。設定自己的密碼之後才能繼續使用後台。' : `登入帳號：<span class="mono">${esc(S.me.user.username)}</span>`}</p>
    <div class="errbox" id="authErr" hidden></div>
    <form id="fPassword" class="form" novalidate>
      <input type="text" name="username" value="${esc(S.me.user.username)}" autocomplete="username" hidden>
      <label>${forced ? '一次性密碼' : '目前的密碼'}<input name="old" type="password" autocomplete="current-password" required maxlength="256"></label>
      <label>新密碼<span class="hint">至少 8 個字</span><input name="pw1" type="password" autocomplete="new-password" required minlength="8" maxlength="256"></label>
      <label>再輸入一次<input name="pw2" type="password" autocomplete="new-password" required minlength="8" maxlength="256"></label>
      <button class="btn primary block" type="submit">${forced ? '設定新密碼' : '更新密碼'}</button>
    </form>
    <p class="auth-foot">${forced ? '<button class="linkbtn" data-act="logout">登出</button>' : '<a href="#overview">← 回到後台</a>'}</p></div>`, forced ? '設定新密碼' : '修改密碼');
}
SUBMIT.fPassword = async (f, fd) => {
  const old = String(fd.get('old') || ''), pw = String(fd.get('pw1') || '');
  if (!old) return authErr(S.me && S.me.user.must_change_password ? '請輸入一次性密碼。' : '請輸入目前的密碼。');
  const err = checkNewPw(pw, String(fd.get('pw2') || ''));
  if (err) return authErr(err);
  if (old === pw) return authErr('新密碼不能跟原本的一樣。');
  await busy($('button[type=submit]', f), async () => {
    try {
      await api('/me/password', { method: 'POST', body: { old_password: old, new_password: pw }, noAuthRedirect: true });
      S.me = null;
      if (!(await loadMe())) return;
      go('overview'); toast('密碼已更新。');
    } catch (e) {
      if (e.status === 401 && e.code !== 'bad_credentials' && e.code !== 'bad_old_password') { onLoggedOut(); return; }
      authErr(e.code === 'bad_credentials' || e.code === 'bad_old_password' ? '目前的密碼不正確。' : e.message);
    }
  });
};
ACT.logout = async () => {
  try { await api('/logout', { method: 'POST', noAuthRedirect: true }); } catch (e) { /* ignore */ }
  resetState(); S.me = null; S.returnTo = null;
  location.hash = 'login';
  toast('已登出');
};

/* ---------- polling: overview / device every 30 s, badge everywhere ---------- */
let pollBusy = false;
async function poll() {
  if (!S.me || document.hidden || pollBusy || $('#app').hidden || S.me.user.must_change_password) return;
  pollBusy = true;
  try {
    const b = await api('/badge'); setBadge(b.open_alerts);
    if (POLL[S.page]) await POLL[S.page]();
    else updateClock();
    setLive(true);
  } catch (e) { setLive(false); }
  finally { pollBusy = false; }
}

/* ---------- event wiring ---------- */
function boot() {
  document.addEventListener('mouseover', e => { const t = e.target.closest('[data-tip]'); if (t) showTip(t, e.clientX, e.clientY); else hideTip(); });
  document.addEventListener('mousemove', e => { if (!tip().hidden) placeTip(e.clientX, e.clientY); });
  document.addEventListener('focusin', e => { const t = e.target.closest('[data-tip]'); if (t) { const r = t.getBoundingClientRect(); showTip(t, r.right, r.bottom); } else hideTip(); });
  document.addEventListener('scroll', hideTip, true);
  document.addEventListener('click', e => {
    if (e.target.id === 'modal') { if (!modalSticky) closeModal(); return; }
    const t = e.target.closest('[data-act]');
    if (!t || t.disabled) return;
    const fn = ACT[t.dataset.act];
    if (!fn) return;
    Promise.resolve(fn(t, t.dataset.v, e)).catch(err => { if (!isRedirectErr(err)) toastErr(err); });
  });
  document.addEventListener('submit', e => {
    const f = e.target, fn = SUBMIT[f.id];
    e.preventDefault();
    if (fn) Promise.resolve(fn(f, new FormData(f))).catch(err => { if (!isRedirectErr(err)) toastErr(err); });
  });
  document.addEventListener('keydown', e => {
    if (e.key === 'Escape' && !$('#modal').hidden && !modalSticky) { closeModal(); return; }
    if (e.key === 'Enter' && e.target.matches && e.target.matches('tr[data-act]')) e.target.click();
    if (e.key === 'Enter' && e.target.matches && e.target.matches('.chip-in')) { e.preventDefault(); ACT['chip-add'] && ACT['chip-add'](e.target); }
    if (e.key === 'Enter' && e.target.matches && e.target.matches('.ft-custom')) { e.preventDefault(); e.target.blur(); }
  });
  document.addEventListener('change', e => { for (const fn of CHANGE) if (fn(e.target, e) === true) return; });
  document.addEventListener('input', e => { for (const fn of INPUT) if (fn(e.target, e) === true) return; });
  window.addEventListener('hashchange', () => { route(); window.scrollTo(0, 0); });
  document.addEventListener('visibilitychange', () => { if (!document.hidden) poll(); });
  setInterval(poll, 30000);
  route();
}
ACT['close-modal'] = () => closeModal();
ACT.confirm = async () => { const f = pending; closeModal(); if (f) await f(); };
ACT.copy = (t, v) => copyText(v, t);
ACT.retry = () => route();
ACT['open-dev'] = (t, v, e) => { if (!e.target.closest('a')) location.hash = 'device/' + v; };
document.addEventListener('DOMContentLoaded', boot);
