'use strict';
/* 遠端設定 #settings[/<scope>] — three layers: all → company:<id> → device:<id>.
   Same model as the demo (layer / eff / sourceOf / setVal / diff); only changed layers are sent to POST /settings/save. */

const WIN = {
  all: { short: '全天', ranges: [[0, 1440]] },
  lunch_night: { short: '午休＋下班後', ranges: [[0, 480], [720, 780], [1080, 1440]] },
  night: { short: '只在下班後', ranges: [[0, 480], [1080, 1440]] },
};
const FIELDS = [
  { g: '上傳', k: 'upInterval', label: '多久上傳一次', help: '截圖和事件打包成一包上傳。間隔越短，後台看到的資料越即時；越長，每包越大。', type: 'select', opts: [[15, '每 15 分鐘'], [30, '每 30 分鐘'], [60, '每 1 小時'], [240, '每 4 小時'], [1440, '每天一次（18:00）']] },
  { g: '上傳', k: 'upWindow', label: '只在這些時段上傳', help: '避開上班尖峰，不跟客戶搶網路。午休＝12–13 點，下班後＝18 點到隔天 8 點，以每台電腦的當地時間計算。', type: 'select', opts: [['all', '全天'], ['lunch_night', '午休＋下班後'], ['night', '只在下班後']] },
  { g: '上傳', k: 'bandwidth', label: '上傳速度上限', help: '每台電腦上傳時最多用多少網速。', type: 'select', opts: [[1, '1 Mbps'], [2, '2 Mbps'], [5, '5 Mbps'], [10, '10 Mbps'], [0, '不限制']] },
  { g: '上傳', k: 'keepDays', label: '上傳成功後，本機再保留', help: '伺服器確認收到才開始算；還沒上傳成功的資料一律不刪。', type: 'select', opts: [[0, '不保留（立即刪除）'], [3, '3 天'], [7, '7 天'], [14, '14 天']] },
  { g: '心跳', k: 'hb', label: '多久回報一次狀態', help: '每次心跳只有幾 KB：在不在線、每一項最後成功的時間和數量。後台的指令也是跟著心跳回覆送下去。', type: 'select', opts: [[1, '每 1 分鐘'], [2, '每 2 分鐘'], [5, '每 5 分鐘']] },
  { g: '心跳', k: 'lostAfter', label: '幾次沒回報算失聯', help: '沒收到「我要關機了」，又連續沒有心跳，就判定失聯。', type: 'select', opts: [[3, '連續 3 次'], [5, '連續 5 次'], [10, '連續 10 次']] },
  { g: '截圖', k: 'shotGap', label: '兩張截圖最少間隔', help: '有操作才截圖；連續操作時，最快多久截一張。', type: 'select', opts: [[0.5, '0.5 秒'], [1, '1 秒'], [2, '2 秒'], [5, '5 秒']] },
  { g: '截圖', k: 'shotWidth', label: '截圖最大寬度', help: '越寬越清楚，檔案也越大（大約跟寬度的平方成正比）。', type: 'select', opts: [[1280, '1280 px'], [1600, '1600 px'], [1920, '1920 px'], [2560, '2560 px']] },
  { g: '截圖', k: 'shotQ', label: '截圖畫質', help: '20–95，數字越大越清楚、檔案越大。', type: 'range', min: 20, max: 95, step: 5 },
  { g: '記錄哪些內容', k: 'screenshots', label: '截圖', type: 'toggle' },
  { g: '記錄哪些內容', k: 'clicks', label: '滑鼠點擊', type: 'toggle' },
  { g: '記錄哪些內容', k: 'element', label: '點到的按鈕、輸入框名稱', type: 'toggle' },
  { g: '記錄哪些內容', k: 'typed', label: '打字內容', type: 'toggle' },
  { g: '記錄哪些內容', k: 'shortcuts', label: '快捷鍵', type: 'toggle' },
  { g: '記錄哪些內容', k: 'appwin', label: '應用程式與視窗切換', type: 'toggle' },
  { g: '記錄哪些內容', k: 'url', label: '瀏覽器網址', type: 'toggle' },
  { g: '記錄哪些內容', k: 'wintext', label: '視窗裡的文字', type: 'toggle' },
  { g: '記錄哪些內容', k: 'clipboard', label: '複製／貼上動作', type: 'toggle' },
  { g: '記錄哪些內容', k: 'clipContent', label: '複製的文字內容', help: '「複製／貼上動作」開啟時才有效。', type: 'toggle' },
  { g: '記錄哪些內容', k: 'process', label: '各程式的 CPU、記憶體用量', type: 'toggle' },
  { g: '記錄哪些內容', k: 'excluded', label: '不記錄的應用程式', help: '切到這些程式時，只留一筆「切換」紀錄，不記內容、不截圖。', type: 'list' },
];
const DEFAULTS = { upInterval: 60, upWindow: 'all', bandwidth: 5, keepDays: 3, hb: 1, lostAfter: 3, shotGap: 1, shotWidth: 1600, shotQ: 60,
  screenshots: true, clicks: true, element: true, typed: true, shortcuts: true, appwin: true, url: true, wintext: true, clipboard: true, clipContent: true, process: true,
  excluded: ['1Password', 'Bitwarden', 'LastPass', 'Dashlane', 'KeePassXC', '鑰匙圈存取', '認證管理員'] };
const EXCL_MAX = 50, EXCL_LEN = 64;

const optLabel = (k, v) => { if (v === undefined || v === null) return '—'; const f = FIELDS.find(x => x.k === k); const o = f && f.opts && f.opts.find(o => String(o[0]) === String(v)); return o ? o[1] : String(v); };
function ruleText(c) {
  c = c || {};
  return `${optLabel('upInterval', c.upInterval)} · ${c.upWindow ? (WIN[c.upWindow] || { short: c.upWindow }).short : '—'} · ${optLabel('bandwidth', c.bandwidth)}`;
}
function fmtVal(k, v) {
  if (v === undefined) return '恢復繼承';
  const f = FIELDS.find(x => x.k === k);
  if (!f) return JSON.stringify(v);
  if (f.type === 'toggle') return v ? '開啟' : '關閉';
  if (f.type === 'list') return v.join('、');
  if (f.type === 'range') return String(v);
  return optLabel(k, v);
}
const fmtM = m => { m = ((m % 1440) + 1440) % 1440; return pad2(Math.floor(m / 60)) + ':' + pad2(m % 60); };
function uploadTicks(c) {
  const r = (WIN[c.upWindow] || WIN.all).ranges;
  const inW = m => r.some(([a, b]) => m >= a && m < b);
  if (c.upInterval === 1440) return [inW(1080) ? 1080 : r[0][0]];
  const out = [];
  for (let m = 0; m < 1440; m += c.upInterval || 60) if (inW(m)) out.push(m);
  return out;
}
function nextTick(c, nowLocal) {
  const t = uploadTicks(c);
  const n = t.find(x => x > nowLocal);
  return n !== undefined ? { m: n, tomorrow: false } : { m: t[0], tomorrow: true };
}
function estimate(c) {
  const shots = c.screenshots ? Math.round(1100 * Math.pow(1 / c.shotGap, 0.45)) : 0;
  const kb = 170 * Math.pow(c.shotWidth / 1600, 2) * Math.pow(c.shotQ / 60, 1.2);
  const shotMB = shots * kb / 1000, evMB = 150;
  const total = shotMB + evMB;
  return { shots, kb, shotMB, evMB, total, minutes: c.bandwidth ? total * 8 / c.bandwidth / 60 : null };
}

/* ---------- state ---------- */
const st = { saved: null, draft: null, meta: null, scope: null };
RESETS.push(() => Object.assign(st, { saved: null, draft: null, meta: null, scope: null }));
const same = (a, b) => JSON.stringify(a) === JSON.stringify(b);
const scopeSplit = s => { const i = String(s).indexOf(':'); return i < 0 ? [s, null] : [s.slice(0, i), s.slice(i + 1)]; };
const sDev = id => st.meta && st.meta.devices.find(d => String(d.id) === String(id));
const sCo = id => st.meta && st.meta.companies.find(c => String(c.id) === String(id));
const devCoScope = d => d ? 'company:' + d.company_id : null;

function layer(scope, s = st.draft) { return s[scope] || (s[scope] = {}); }
function eff(scope, s = st.draft) {
  const all = Object.assign({}, DEFAULTS, s.all || {});
  if (scope === 'all') return all;
  const [t, id] = scopeSplit(scope);
  if (t === 'company') return Object.assign(all, s[scope] || {});
  const cs = devCoScope(sDev(id));
  return Object.assign(all, (cs && s[cs]) || {}, s[scope] || {});
}
function parentScope(scope) {
  if (scope === 'all') return null;
  const [t, id] = scopeSplit(scope);
  return t === 'company' ? 'all' : (devCoScope(sDev(id)) || 'all');
}
function sourceOf(scope, key, s = st.draft) {
  if (scope === 'all') return 'all';
  const [t, id] = scopeSplit(scope);
  if (t === 'device') {
    if (s[scope] && key in s[scope]) return scope;
    const cs = devCoScope(sDev(id));
    return cs && s[cs] && key in s[cs] ? cs : 'all';
  }
  return s[scope] && key in s[scope] ? scope : 'all';
}
function setVal(scope, key, val) {
  if (scope === 'all') { st.draft.all = st.draft.all || {}; st.draft.all[key] = val; return; }
  const p = eff(parentScope(scope)), L = layer(scope);
  if (same(p[key], val)) delete L[key]; else L[key] = val;
}
function scopeName(scope) {
  if (scope === 'all') return S.isPlat ? '全部電腦' : '平台預設';
  const [t, id] = scopeSplit(scope);
  if (t === 'company') { const c = sCo(id); return c ? c.short : coShort(Number(id)); }
  const d = sDev(id); return d ? `${d.label} ${d.user_name}` : scope;
}
const scopeCo = scope => { if (scope === 'all') return null; const [t, id] = scopeSplit(scope); return t === 'company' ? Number(id) : (sDev(id) || {}).company_id; };
function devicesIn(scope) {
  const ds = st.meta.devices;
  if (scope === 'all') return ds;
  const [t, id] = scopeSplit(scope);
  return t === 'company' ? ds.filter(d => String(d.company_id) === id) : ds.filter(d => String(d.id) === id);
}
function scopeOffset(scope) {
  const c = scopeCo(scope); if (c == null) return S.tz;
  const co = sCo(c); return co && typeof co.utc_offset_min === 'number' ? co.utc_offset_min : coOff(c);
}
const allScopes = () => ['all', ...st.meta.companies.map(c => 'company:' + c.id), ...st.meta.devices.map(d => 'device:' + d.id)];
function diffAll(a, b) {
  const out = [];
  for (const s of allScopes()) {
    const la = a[s] || {}, lb = b[s] || {};
    for (const k of new Set([...Object.keys(la), ...Object.keys(lb)])) if (!same(la[k], lb[k])) out.push({ s, k, to: lb[k] });
  }
  return out;
}
const hasUnsaved = () => !!(st.saved && st.meta && diffAll(st.saved, st.draft).length);
function scopeAllowed(scope) {
  if (scope === 'all') return true;            // company admins can look at 平台預設 (read-only)
  const [t, id] = scopeSplit(scope);
  if (t === 'company') return !!sCo(id);
  if (t === 'device') return !!sDev(id);
  return false;
}
const readOnly = scope => scope === 'all' && !st.meta.editable_all;
function loadSettings(r) {
  st.meta = { editable_all: r.editable_all !== false, versions: r.versions || {}, companies: (r.companies || []).slice().sort((a, b) => a.id - b.id), devices: (r.devices || []).slice().sort(byLabel) };
  st.saved = clone(r.layers || {});
  if (!st.saved.all) st.saved.all = clone(DEFAULTS);
  st.draft = clone(st.saved);
  mergeCompanies(st.meta.companies);
}

/* ---------- page ---------- */
PAGES.settings = async (arg, live) => {
  if (arg) st.scope = arg;
  const dirty = hasUnsaved();
  if (st.saved) drawSettings(); else $('#page-settings').innerHTML = loadingHtml();
  if (dirty) return;                       // keep the unsaved draft (like the demo); reload after save/discard
  const r = await api('/settings');
  if (!live()) return;
  if (hasUnsaved()) return;               // user started editing while we were loading
  loadSettings(r);
  drawSettings();
};
function renderTree() {
  const item = (scope, label, cnt, lvl) => {
    const o = scope === 'all' ? 0 : Object.keys(layer(scope)).length;
    return `<button class="ti lvl${lvl}${scope === st.scope ? ' on' : ''}" data-act="scope" data-v="${esc(scope)}"><span>${esc(label)}</span>${o ? `<em class="ovr">${o} 項自訂</em>` : ''}${cnt != null ? `<span class="cnt">${cnt} 台</span>` : ''}</button>`;
  };
  let h = item('all', S.isPlat ? '全部電腦（預設值）' : '平台預設（只能看）', st.meta.devices.length, 0);
  for (const c of st.meta.companies) {
    const ds = st.meta.devices.filter(d => d.company_id === c.id);
    h += item('company:' + c.id, c.short, ds.length, 1);
    ds.forEach(d => { h += item('device:' + d.id, `${d.label} ${d.user_name}`, null, 2); });
  }
  if (S.isPlat && !st.meta.companies.length) h += '<p class="muted" style="font-size:12px;margin:8px 10px">還沒有公司。建立公司帳號後，可以替每家公司、每台電腦另外設定。</p>';
  return h;
}
function fieldRow(f, scope, e, before, ro) {
  const v = e[f.k], src = sourceOf(scope, f.k), own = scope !== 'all' && src === scope;
  const changed = !same(before[f.k], v) || sourceOf(scope, f.k, st.saved) !== src;
  const dis = ro ? ' disabled' : '';
  let ctl = '';
  if (f.type === 'select') {
    const opts = f.opts.some(o => String(o[0]) === String(v)) ? f.opts : f.opts.concat([[v, String(v)]]);
    ctl = `<select data-key="${f.k}" aria-label="${esc(f.label)}"${dis}>${opts.map(([ov, ol]) => `<option value="${esc(ov)}"${String(ov) === String(v) ? ' selected' : ''}>${esc(ol)}</option>`).join('')}</select>`;
  }
  if (f.type === 'range') ctl = `<div class="range"><input type="range" data-key="${f.k}" min="${f.min}" max="${f.max}" step="${f.step}" value="${esc(v)}" aria-label="${esc(f.label)}"${dis}><output>${esc(v)}</output></div>`;
  if (f.type === 'toggle') ctl = `<label class="sw"><input type="checkbox" data-key="${f.k}"${v ? ' checked' : ''} aria-label="${esc(f.label)}"${dis}><span></span></label>`;
  if (f.type === 'list') {
    const list = Array.isArray(v) ? v : [];
    ctl = `<div class="chips">${list.map((x, i) => `<span class="chip">${esc(x)}${ro ? '' : `<button data-act="chip-del" data-v="${i}" aria-label="移除 ${esc(x)}">×</button>`}</span>`).join('')}${ro ? '' : `<input class="chip-in" data-list="${f.k}" maxlength="${EXCL_LEN}" placeholder="＋ 輸入名稱按 Enter" aria-label="新增不記錄的應用程式">`}</div>`;
  }
  const srcHtml = scope === 'all' ? `<span class="src">${ro ? '平台預設' : '預設值'}</span>`
    : own ? `<span class="src own">本層自訂</span><button class="linkbtn" data-act="reset-field" data-v="${f.k}">恢復繼承</button>`
    : `<span class="src">跟著「${esc(scopeName(src))}」</span>`;
  return `<div class="frow${f.type === 'toggle' ? ' tog' : ''}${f.type === 'list' ? ' list' : ''}${changed ? ' changed' : ''}${ro ? ' ro' : ''}"><div class="fl"><b>${f.label}</b>${f.help ? `<small>${f.help}</small>` : ''}</div><div class="fc">${ctl}</div><div class="fs">${srcHtml}</div></div>`;
}
function drawSettings() {
  if (!st.meta) return;
  if (!st.scope || !scopeAllowed(st.scope)) st.scope = S.isPlat ? 'all' : 'company:' + S.me.user.company_id;
  if (!scopeAllowed(st.scope)) st.scope = 'all';
  const scope = st.scope, e = eff(scope), before = eff(scope, st.saved), ro = readOnly(scope);
  const t = scope === 'all' ? 'all' : scopeSplit(scope)[0];
  const explain = t === 'all' ? (ro ? '這是平台預設值，由平台管理員設定。你們公司沒有另外自訂的項目都跟著這裡。這裡只能看，不能改。' : '這裡是預設值。沒有另外自訂的客戶和電腦，都跟著這裡。各公司管理員看得到、但不能改。')
    : t === 'company' ? (S.isPlat ? '只影響這家客戶的電腦。沒改的項目跟著「全部電腦」；改了就變成「本層自訂」。' : '你可以改全公司和每一台電腦的設定。沒改的項目跟著「平台預設」（由平台管理員設定）。')
    : '只影響這一台。沒改的項目跟著客戶或平台的設定。';
  let form = '', g = '';
  for (const f of FIELDS) {
    if (f.g !== g) { if (g) form += '</div>'; form += `<div class="fgroup"><h3>${f.g}</h3>`; g = f.g; }
    form += fieldRow(f, scope, e, before, ro);
  }
  form += '</div>';

  const devs = devicesIn(scope), on = devs.filter(d => d.state === 'online').length;
  const est = estimate(e), off = scopeOffset(scope), shift = off - S.tz;
  const nowLocal = minOfDay(nowU(), off);
  const ticks = uploadTicks(e), nx = nextTick(e, nowLocal);
  const win = (WIN[e.upWindow] || WIN.all).ranges.map(([a, b]) => `<span class="w" style="left:${a / 14.4}%;width:${(b - a) / 14.4}%"></span>`).join('');
  const tk = ticks.map(m => `<span class="t" style="left:${m / 14.4}%" data-tip="${fmtM(m)}"></span>`).join('');
  const shotPct = est.total ? est.shotMB / est.total * 100 : 0;
  const tzShort = tzName(S.tz).replace(/時間$/, '');
  const applyTxt = devs.length
    ? `<b style="color:var(--ink)">${devs.length} 台電腦</b>：在線的 ${on} 台在下一次心跳（${e.hb} 分鐘內）套用${devs.length - on ? `；其餘 ${devs.length - on} 台開機後套用` : ''}。`
    : '目前沒有電腦。之後連上的電腦會直接套用這裡的設定。';
  const pv = `<div class="card pv">
      <section><h3>套用到</h3><p>${applyTxt}</p></section>
      <section><h3>每台每天預估上傳</h3>
        <div class="big">≈ ${nf(Math.round(est.total))}<small>MB</small></div>
        <div class="sbar"><span style="width:${shotPct}%;background:var(--s-a)"></span><span style="flex:1;background:var(--s-b)"></span></div>
        <div class="lg"><span class="k"><i style="background:var(--s-a)"></i>截圖 ${nf(Math.round(est.shotMB))} MB</span><span class="k"><i style="background:var(--s-b)"></i>事件資料 ${est.evMB} MB</span></div>
        <p style="margin-top:8px">${est.minutes == null ? '不限速，上傳時間取決於客戶網路。' : `以 ${e.bandwidth} Mbps 上傳，一天合計約 ${Math.max(1, Math.round(est.minutes))} 分鐘。`}</p>
        <small>依實測粗估：1600 px、畫質 60 時每張約 170 KB，每人每天約 1,100 張；事件資料約 150 MB（未壓縮，上傳時會再壓縮）。</small>
      </section>
      <section><h3>上傳時間表（${shift ? '當地時間' : tzName(S.tz)}）</h3>
        <div class="sched">${win}${tk}<span class="nowm" style="left:${nowLocal / 14.4}%" data-tip="現在 ${fmtM(nowLocal)}"></span></div>
        <div class="axis"><span style="left:0">00</span><span style="left:25%">06</span><span style="left:50%">12</span><span style="left:75%">18</span><span style="left:100%">24</span></div>
        <p>下一次上傳：<b style="color:var(--ink)">${nx.tomorrow ? '明天 ' : ''}${fmtM(nx.m)}</b>${shift ? `（${esc(tzShort)} ${fmtM(nx.m - shift)}）` : ''} · 一天最多 ${ticks.length} 次</p>
        <small>淺藍＝允許上傳的時段，直線＝上傳時間點。電腦關機時不上傳，開機後自動補傳。</small>
      </section>
      <section><h3>失聯判定</h3><p>每 ${e.hb} 分鐘心跳一次；沒說要關機又連續 ${e.lostAfter} 次沒收到（約 ${e.hb * e.lostAfter} 分鐘）→ 判定失聯。</p></section>
    </div>`;
  const nChanges = diffAll(st.saved, st.draft).length;
  if (scope.startsWith('device:')) { const d = sDev(scopeSplit(scope)[1]); if (d) $('#pageSub').textContent = `${d.label} ${d.user_name} · ${coShort(d.company_id)}`; }
  else $('#pageSub').textContent = TITLES.settings[1];
  $('#page-settings').innerHTML = `
    <div class="set-grid">
      <div class="card tree">${renderTree()}</div>
      <div class="card"><h2 style="margin-bottom:2px">${esc(scopeName(scope))}${scope.startsWith('device:') ? ` <a href="#device/${esc(scopeSplit(scope)[1])}" style="font-size:12.5px;font-weight:400">看這台 →</a>` : ''}</h2><p class="muted" style="margin:0 0 4px;font-size:13px">${explain}</p>${form}</div>
      ${pv}
    </div>
    <div class="savebar"${nChanges ? '' : ' hidden'}><span>有 ${nChanges} 項變更還沒儲存（左邊有黃線的那幾行）</span><span style="display:flex;gap:8px"><button class="btn ghost" data-act="discard">放棄</button><button class="btn primary" data-act="save">儲存並下發</button></span></div>`;
}
const keepFocus = sel => { const el = sel && $(sel); if (el) el.focus(); };

ACT.scope = (t, v) => { location.hash = 'settings/' + v; };
ACT['reset-field'] = (t, v) => { if (readOnly(st.scope)) return; delete layer(st.scope)[v]; drawSettings(); };
ACT['chip-del'] = (t, v) => {
  if (readOnly(st.scope)) return;
  const list = (eff(st.scope).excluded || []).slice(); list.splice(Number(v), 1);
  setVal(st.scope, 'excluded', list); drawSettings();
};
ACT['chip-add'] = el => {
  if (readOnly(st.scope)) return;
  const val = el.value.trim(); if (!val) return;
  if (val.length > EXCL_LEN) { toast(`名稱最多 ${EXCL_LEN} 個字。`); return; }
  const list = (eff(st.scope).excluded || []).slice();
  if (list.includes(val)) { el.value = ''; toast('已經在清單裡了'); return; }
  if (list.length >= EXCL_MAX) { toast(`最多 ${EXCL_MAX} 個程式。`); return; }
  list.push(val); setVal(st.scope, 'excluded', list); drawSettings(); keepFocus('.chip-in');
};
ACT.discard = async () => {
  st.draft = clone(st.saved); drawSettings(); toast('已放棄未儲存的變更');
  try { const r = await api('/settings'); if (!hasUnsaved()) { loadSettings(r); if (S.page === 'settings') drawSettings(); } } catch (e) { /* keep what we have */ }
};
ACT.save = async t => {
  const ch = diffAll(st.saved, st.draft);
  if (!ch.length) return;
  const scopes = [...new Set(ch.map(c => c.s))].filter(s => s !== 'all' || st.meta.editable_all);
  const layers = {};
  for (const s of scopes) layers[s] = s === 'all' ? Object.assign({}, DEFAULTS, st.draft.all) : Object.assign({}, st.draft[s] || {});
  const affected = new Set(); scopes.forEach(s => devicesIn(s).forEach(d => affected.add(d.id)));
  const devs = st.meta.devices.filter(d => affected.has(d.id)), on = devs.filter(d => d.state === 'online').length;
  await busy(t, async () => {
    const r = await api('/settings/save', { method: 'POST', body: { layers } });
    loadSettings(r); drawSettings();
    S.ovAt = 0;   // next overview fetch picks up new next-upload times
    toast(`已儲存 ${ch.length} 項變更。${devs.length ? `在線的 ${on} 台會在下一次心跳套用${devs.length - on ? `，其餘 ${devs.length - on} 台開機後套用` : ''}。` : ''}`);
  });
};
CHANGE.push(el => {
  if (!el.dataset || !el.dataset.key || !$('#page-settings').contains(el)) return false;
  if (readOnly(st.scope)) return true;
  const f = FIELDS.find(x => x.k === el.dataset.key); if (!f) return true;
  const v = f.type === 'toggle' ? el.checked : f.type === 'range' ? Number(el.value) : typeof f.opts[0][0] === 'number' ? Number(el.value) : el.value;
  setVal(st.scope, f.k, v); drawSettings(); keepFocus(`[data-key="${f.k}"]`);
  return true;
});
INPUT.push(el => {
  if (el.type === 'range' && el.dataset && el.dataset.key) { el.nextElementSibling.textContent = el.value; return true; }
  return false;
});
window.addEventListener('beforeunload', e => { if (hasUnsaved()) { e.preventDefault(); e.returnValue = ''; } });
