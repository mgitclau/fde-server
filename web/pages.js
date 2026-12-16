'use strict';
/* Pages: overview, device detail, alerts, uploads, events, server info. Helpers come from app.js. */

/* ======================================================================
   裝置總覽 #overview
   ====================================================================== */
const ov = { co: 'all', status: 'all', q: '' };
RESETS.push(() => { ov.co = 'all'; ov.status = 'all'; ov.q = ''; });

const devNeeds = d => !!d.needs_attention;
function devRank(d) {
  if (d.state === 'lost') return 0;
  if (d.lights && Object.values(d.lights).some(l => l && l.status === 'crit')) return 1;
  if (devNeeds(d)) return 2;
  return d.state === 'online' ? 3 : 4;
}
function ovSkeleton() {
  const sec = $('#page-overview');
  if ($('#ovTable', sec)) return;
  sec.innerHTML = `
    <div id="ovEmpty" hidden></div>
    <div id="ovMain">
      <div class="kpis" id="ovKpis"></div>
      <div class="note"><span>💡</span><span><b>顏色是後台判斷的。</b>電腦只回報每一項「最後一次成功的時間＋最近 1 小時記了多少」。例如滑鼠在動、截圖卻是 0 → 紅；人不在座位、什麼都沒記到 → 灰（閒置，不算故障）。有問題的電腦排在最上面。</span></div>
      <div class="toolbar">
        <div class="seg" id="ovCust" hidden></div>
        <input class="search" id="ovSearch" type="search" placeholder="搜尋電腦、使用者或部門" aria-label="搜尋">
        <span class="grow"></span>
        <button class="btn" data-act="go-newkey">＋ 新增使用者／金鑰</button>
      </div>
      <div class="card flush">
        <div class="tbl-wrap"><table class="tbl wide" id="ovTable"></table></div>
        <div class="legend-bar">
          <div class="lg"><span class="k"><span class="lt good">✓</span>正常</span><span class="k"><span class="lt warn">!</span>注意</span><span class="k"><span class="lt crit">✕</span>異常</span><span class="k"><span class="lt idle">–</span>閒置／無資料</span></div>
          <div class="lg">${SEG_LEGEND}</div>
        </div>
      </div>
    </div>`;
  $('#ovSearch').value = ov.q;
}
PAGES.overview = async (arg, live) => {
  ovSkeleton();
  if (S.ov) drawOverview();
  else $('#ovTable').innerHTML = '<tbody><tr><td class="empty">載入中…</td></tr></tbody>';
  const d = await api('/overview');
  if (!live()) return;
  setOverview(d);
  drawOverview();
};
POLL.overview = async () => {
  const d = await api('/overview');
  setOverview(d);
  if (S.page === 'overview') { ovSkeleton(); drawOverview(); }
};
function drawOverview() {
  const data = S.ov; if (!data) return;
  const all = data.devices || [], cos = data.companies || [], now = data.now || nowU();
  const empty = $('#ovEmpty'), main = $('#ovMain');
  if (!all.length) { empty.innerHTML = onboardingHtml(cos); empty.hidden = false; main.hidden = true; return; }
  empty.hidden = true; main.hidden = false;
  if (ov.co !== 'all' && !cos.some(c => String(c.id) === ov.co)) ov.co = 'all';
  const list = all.filter(d => ov.co === 'all' || String(d.company_id) === ov.co);
  const on = list.filter(d => d.state === 'online');
  const c = { all: list.length, online: on.length, off: list.filter(d => d.state === 'off').length, lost: list.filter(d => d.state === 'lost').length, issue: list.filter(devNeeds).length };
  const tile = (k, l, v, s, cls = '') => `<button class="kpi${ov.status === k ? ' on' : ''}" data-act="ov-status" data-v="${k}" aria-pressed="${ov.status === k}"><div class="l">${l}</div><div class="v ${cls}">${v}<small>台</small></div><div class="s">${s}</div></button>`;
  let byCust;
  if (S.isPlat) {
    const shown = ov.co === 'all' ? cos : cos.filter(x => String(x.id) === ov.co);
    byCust = shown.slice(0, 4).map(x => `${esc(x.name)} ${list.filter(d => d.company_id === x.id).length}`).join(' · ') + (shown.length > 4 ? ' …' : '');
  } else byCust = esc(coShort(S.me.user.company_id));
  $('#ovKpis').innerHTML =
    tile('all', '電腦總數', c.all, byCust) +
    tile('online', '在線', c.online, `使用中 ${on.filter(d => d.activity !== 'idle').length} · 閒置 ${on.filter(d => d.activity === 'idle').length}`) +
    tile('off', '關機／未執行', c.off, '有送出「我要關機了」或金鑰已停用') +
    tile('lost', '失聯', c.lost, '沒心跳，也沒說要關機', c.lost ? 'crit' : '') +
    tile('issue', '需要處理', c.issue, '有紅燈、黃燈、失聯、舊版或積壓', c.issue ? 'warn' : '');
  const seg = $('#ovCust');
  seg.hidden = !(S.isPlat && cos.length > 1);
  seg.innerHTML = [['all', '全部客戶'], ...cos.map(x => [String(x.id), x.short])].map(([k, l]) => `<button class="${ov.co === k ? 'on' : ''}" data-act="ov-cust" data-v="${esc(k)}">${esc(l)}</button>`).join('');
  const q = ov.q.trim().toLowerCase();
  const fit = d => ov.status === 'all' || (ov.status === 'issue' ? devNeeds(d) : d.state === ov.status);
  const hay = d => [d.label, d.user_name, d.dept, d.hostname].join(' ').toLowerCase();
  const rows = list.filter(d => fit(d) && (!q || hay(d).includes(q))).sort((a, b) => devRank(a) - devRank(b) || byLabel(a, b));
  const head = `<thead><tr><th>電腦／使用者</th><th>客戶</th><th>狀態</th>${CHECKS.map(([, n]) => `<th class="c">${n}</th>`).join('')}<th>今天 00:00 → 24:00</th><th class="n">待上傳</th><th>版本</th></tr></thead>`;
  const body = rows.map(d => `<tr class="click" data-act="open-dev" data-v="${d.id}" tabindex="0">
      <td class="who"><b>${esc(d.label)}</b><small>${esc(d.user_name)} · ${esc(d.dept || '—')} · ${osShort(d)}</small></td>
      <td class="nowrap">${esc(coShort(d.company_id))}</td>
      <td>${statePill(d)}<span class="cell-sub">${esc(stateSub(d))}</span></td>
      ${CHECKS.map(([k, n]) => `<td class="c">${light(d, k, n)}</td>`).join('')}
      <td style="min-width:170px">${strip(d.segments, false, now)}</td>
      <td class="n">${backlogCell(d)}</td>
      <td>${verCell(d, data.latest_version)}</td></tr>`).join('');
  $('#ovTable').innerHTML = head + `<tbody>${body || `<tr><td colspan="${CHECKS.length + 6}" class="empty">沒有符合條件的電腦</td></tr>`}</tbody>`;
}
function onboardingHtml(cos) {
  const hasCo = cos.length > 0, plat = S.isPlat;
  const step = (cls, title, text, btn = '') => `<li class="${cls}"><span><b>${title}</b><small>${text}</small></span>${btn}</li>`;
  return `<div class="card welcome">
      <h2>${plat && !hasCo ? '歡迎使用 FDE Recorder 管理後台' : '還沒有電腦連上來'}</h2>
      <p class="muted" style="margin:0 0 6px;font-size:13px">${plat && !hasCo ? '這是一台全新的伺服器。照下面的順序做，員工的電腦就會出現在這一頁。' : '新增使用者、把連線碼交給員工；電腦連上之後就會出現在這一頁。'}</p>
      <ol class="steps">
        ${plat ? step(hasCo ? 'done' : '', '建立公司帳號', hasCo ? `已建立：${cos.map(c => esc(c.short)).join('、')}` : '每家客戶公司一個帳號。建立後會產生一個設定密碼的連結，交給那家公司的管理員（也可以由你自己代管）。', hasCo ? '' : '<button class="btn primary sm" data-act="new-co">＋ 新增公司帳號</button>') : ''}
        ${step(plat && !hasCo ? 'todo' : '', '新增使用者，產生連線碼', '一台電腦一把金鑰。在「帳號與金鑰」選公司 → 新增使用者，會拿到一串連線碼。', plat && !hasCo ? '' : '<button class="btn primary sm" data-act="go-newkey">＋ 新增使用者</button>')}
        ${step('todo', '員工在電腦上貼上連線碼', '安裝 FDE Recorder → 設定 → 伺服器，貼上連線碼按「連線」。')}
        ${step('todo', '電腦出現在這裡', '連上之後電腦每分鐘回報一次狀態；這一頁每 30 秒自動更新。')}
      </ol>
    </div>
    ${plat ? '<div class="note" style="margin-top:14px;max-width:760px"><span>🔐</span><span><b>員工的軟體只認這台伺服器的憑證指紋。</b>指紋已經包含在連線碼裡，不用另外設定；想核對的話看「<a href="#server">伺服器資訊</a>」。</span></div>' : ''}`;
}
ACT['ov-cust'] = (t, v) => { ov.co = v; drawOverview(); };
ACT['ov-status'] = (t, v) => { ov.status = ov.status === v && v !== 'all' ? 'all' : v; drawOverview(); };
INPUT.push(el => { if (el.id !== 'ovSearch') return false; ov.q = el.value; drawOverview(); return true; });
ACT['go-newkey'] = async () => {
  if (!S.isPlat) { S.pendingNewKey = S.me.user.company_id; go('accounts'); return; }
  const cos = companies();
  if (!cos.length) { toast('先建立一個公司帳號，再在裡面新增使用者。'); go('accounts'); return; }
  if (cos.length === 1) { S.pendingNewKey = cos[0].id; go('accounts/' + cos[0].id); return; }
  go('accounts'); toast('先選一家公司，再在裡面新增使用者');
};

/* ======================================================================
   電腦詳情 #device/<id>
   ====================================================================== */
const dv = { id: null, d: null, dates: null, date: null, pkgs: {} };
RESETS.push(() => Object.assign(dv, { id: null, d: null, dates: null, date: null, pkgs: {} }));
const CMD = { upload_now: '要求立即上傳', recheck: '重新做一次功能檢查', pause: '暫停錄製', resume: '繼續錄製' };
const PERM_NAMES = { accessibility: '輔助使用', input_monitoring: '輸入監控', screen_recording: '螢幕錄製' };

PAGES.device = async (arg, live) => {
  const id = parseInt(arg, 10), sec = $('#page-device');
  if (!id) { go('overview'); return; }
  if (dv.id !== id) { Object.assign(dv, { id, d: null, dates: null, date: null, pkgs: {} }); sec.innerHTML = loadingHtml(); }
  else if (dv.d) drawDevice();
  let d;
  try { [d] = await Promise.all([api('/devices/' + id), ensureOverview().catch(() => null)]); }
  catch (e) {
    if (e.status !== 404) throw e;
    if (live()) sec.innerHTML = `<a class="back" href="#overview">← 回到裝置總覽</a><div class="card"><h2>找不到這台電腦</h2><p class="muted" style="margin:0">可能已經被移除，或不屬於你的公司。</p></div>`;
    return;
  }
  if (!live()) return;
  dv.d = d; drawDevice();
  if (dv.dates == null) loadPkgDates(id);
};
POLL.device = async () => {
  if (!dv.id) return;
  const d = await api('/devices/' + dv.id);
  if (S.page === 'device' && dv.id === d.id) { dv.d = d; drawDevice(); }
};
async function loadPkgDates(id) {
  try {
    const dates = await api(`/devices/${id}/package-dates`);
    if (dv.id !== id) return;
    dv.dates = dates || [];
    if (dv.dates.length && !dv.dates.some(x => x.date === dv.date)) dv.date = dv.dates[0].date;
    drawDl();
    if (dv.date) loadPkgs(id, dv.date);
  } catch (e) { if (dv.id === id && !isRedirectErr(e)) { dv.dates = []; dv.dlErr = e.message; drawDl(); } }
}
async function loadPkgs(id, date) {
  if (dv.pkgs[date]) return;
  try {
    const list = await api(`/devices/${id}/packages?date=${encodeURIComponent(date)}`);
    if (dv.id !== id) return;
    dv.pkgs[date] = list || []; drawDl();
  } catch (e) {
    if (dv.id !== id || isRedirectErr(e)) return;
    if (e.code === 'expired') { dv.pkgs[date] = 'expired'; drawDl(); return; }
    dv.pkgs[date] = []; toastErr(e); drawDl();
  }
}
/* 過了保留期的資料已被伺服器刪除：下載前先問一下這一天還在不在，不在就說明，不要下載出一個錯誤檔 */
ACT.dl = async (t, v, e) => {
  if (e) e.preventDefault();
  const id = dv.id, date = t.dataset.date, href = t.getAttribute('href');
  try {
    const list = await api(`/devices/${id}/packages?date=${encodeURIComponent(date)}`);
    if (!list || !list.length || (t.dataset.upload && !list.some(p => p.upload_id === t.dataset.upload))) {
      toast('這份資料已經不在伺服器上了。'); dv.pkgs[date] = list || []; dv.dates = null; loadPkgDates(id); return;
    }
  } catch (err) {
    if (isRedirectErr(err)) return;
    if (err.code === 'expired') {
      toast('已超過保留期，已刪除'); dv.pkgs[date] = 'expired'; dv.dates = null; loadPkgDates(id); return;
    }
    throw err;
  }
  const a = document.createElement('a'); a.href = href; a.download = ''; document.body.appendChild(a); a.click(); a.remove();
};
function dateLabel(s) {
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(s || ''); if (!m) return s || '';
  const wd = new Date(Date.UTC(+m[1], +m[2] - 1, +m[3])).getUTCDay();
  return `${m[2]}/${m[3]}（${WD[wd]}）${s === ymd(nowU()) ? ' 今天' : ''}`;
}
function nextUpText(d, off) {
  const st = d.state, reason = d.off_reason !== undefined ? d.off_reason : (S.dev[d.id] || {}).off_reason;
  if (st === 'lost') return '失聯中';
  if (st === 'off') return LOST_LIKE.has(reason) ? '不再上傳' : '開機後補傳';
  if (d.next_upload_at == null) return '—';
  return when(d.next_upload_at) + localSuffix(d.next_upload_at, off);
}
function dlHtml() {
  const id = dv.id, dates = dv.dates;
  let body;
  if (dates == null) body = loadingHtml();
  else if (!dates.length) body = `<div class="empty" style="padding:18px 8px">${dv.dlErr ? esc(dv.dlErr) : '伺服器上沒有這台電腦的資料（還沒上傳過，或已超過保留期被刪除）。'}</div>`;
  else {
    const cur = dates.find(x => x.date === dv.date) || dates[0];
    const off = dv.d ? dv.d.company_utc_offset_min : null;
    const opts = dates.map(x => `<option value="${esc(x.date)}"${x.date === cur.date ? ' selected' : ''}>${esc(dateLabel(x.date))} · ${nf(x.count)} 包 · ${fmtSize(x.bytes)}</option>`).join('');
    const pk = dv.pkgs[cur.date];
    const rows = pk == null ? '<tr><td colspan="3" class="empty">載入中…</td></tr>'
      : pk === 'expired' ? '<tr><td colspan="3" class="empty">已超過保留期，已刪除</td></tr>'
      : pk.length ? pk.slice().sort((a, b) => (a.completed_at || 0) - (b.completed_at || 0)).map(p => `<tr><td class="nowrap">${p.completed_at != null ? when(p.completed_at) + localSuffix(p.completed_at, off) : '—'}<span class="cell-sub mono">${esc(p.package_id)}</span></td><td class="n">${fmtSize(p.bytes)}</td><td class="n"><a href="/api/admin/devices/${id}/packages/${encodeURIComponent(p.upload_id)}/download" download data-act="dl" data-date="${esc(cur.date)}" data-upload="${esc(p.upload_id)}">下載</a></td></tr>`).join('')
      : '<tr><td colspan="3" class="empty">這一天沒有資料</td></tr>';
    body = `<div class="dl-row"><select data-dl-date aria-label="選擇日期">${opts}</select><a class="btn primary" href="/api/admin/devices/${id}/download?date=${encodeURIComponent(cur.date)}" download data-act="dl" data-date="${esc(cur.date)}">下載這一天（${nf(cur.count)} 包）</a></div>
      <div class="tbl-wrap" style="max-height:300px;overflow:auto"><table class="tbl"><thead><tr><th>上傳完成／包</th><th class="n">大小</th><th class="n"></th></tr></thead><tbody>${rows}</tbody></table></div>`;
  }
  return `<h2>下載資料</h2><p class="muted" style="font-size:12.5px;margin:-4px 0 12px;line-height:1.6">選一天，整天的資料打包成一個 zip 下載，也可以只下載其中一包。下載的檔案在 FDE Recorder 的「分析」頁匯入就能查看。</p>${body}`;
}
function drawDl() { const el = $('#dvDl'); if (el && S.page === 'device') el.innerHTML = dlHtml(); }
CHANGE.push(el => {
  if (!el.matches('[data-dl-date]')) return false;
  dv.date = el.value; drawDl(); loadPkgs(dv.id, dv.date); return true;
});
function cmdRows(list, hb) {
  if (!list || !list.length) return '<tr><td colspan="3" class="empty">還沒有送過指令</td></tr>';
  return list.slice(0, 8).map(c => {
    let res;
    if (c.result_at == null) res = nowU() - c.created_at > 86400 ? '<span class="pill idle">已過期，電腦沒收到</span>' : `<span class="pill info">等待電腦回報</span><span class="cell-sub">下一次心跳（${hb} 分鐘內）收到</span>`;
    else res = `<span class="pill ${c.ok ? 'good' : 'crit'}">${c.ok ? '完成' : '失敗'}</span>${c.message ? `<span class="cell-sub">${esc(c.message)}</span>` : ''}<span class="cell-sub">${when(c.result_at)} 回報</span>`;
    return `<tr><td class="nowrap">${when(c.created_at)}<span class="cell-sub">${esc(c.created_by || '')}</span></td><td class="nowrap"><b style="font-weight:600">${esc(CMD[c.kind] || c.kind)}</b></td><td><div class="cmd-st">${res}</div></td></tr>`;
  }).join('');
}
function drawDevice() {
  const d = dv.d, sec = $('#page-device');
  if (!d) return;
  const now = nowU(), online = d.state === 'online', set = d.settings || {}, hb = set.hb || 1;
  const off = typeof d.company_utc_offset_min === 'number' ? d.company_utc_offset_min : coOff(d.company_id);
  const latest = S.ov ? S.ov.latest_version : null;
  $('#pageSub').textContent = `${d.label} ${d.user_name} · ${coShort(d.company_id)}`;
  const axis = [0, 3, 6, 9, 12, 15, 18, 21, 24].map(h => `<span${h % 6 ? ' class="o"' : ''} style="left:${h / 24 * 100}%">${pad2(h)}:00</span>`).join('');
  const chkRows = CHECKS.map(([k, n]) => {
    const i = lightInfo(d, k);
    return `<tr><td class="nowrap"><b>${n}</b></td><td class="nowrap"><span style="display:inline-flex;align-items:center;gap:8px">${light(d, k, n)}${i.label}</span></td><td class="n">${esc(i.last)}</td><td class="n">${esc(i.cnt)}</td><td style="min-width:220px;color:var(--ink-2);font-size:13px">${esc(i.why)}</td></tr>`;
  }).join('');
  /* 權限與安裝 */
  const k = d.key;
  const keyTxt = k ? (k.status === 'bound' && !d.detached_at ? '綁定這台' : k.status === 'revoked' ? '已停用' : '已解綁') : '';
  const keyLine = k ? `<div class="perm"><span class="lt ${keyTxt === '綁定這台' ? 'good' : 'idle'}">${keyTxt === '綁定這台' ? '✓' : '–'}</span><b>金鑰 <code class="key">fde_••••${esc(k.tail)}</code></b><a href="#accounts/${d.company_id}" class="muted">${keyTxt} · ${esc(d.hostname || '')}</a></div>` : '';
  const flag = (v, name, onTxt, offTxt) => v == null ? `<div class="perm"><span class="lt idle">–</span><b>${name}</b><span class="muted">還不知道</span></div>`
    : `<div class="perm"><span class="lt ${v ? 'good' : 'warn'}">${v ? '✓' : '!'}</span><b>${name}</b><span class="${v ? 'muted' : ''}" style="${v ? '' : 'color:var(--warn-ink);font-weight:600'}">${v ? onTxt : offTxt}</span></div>`;
  let perm;
  if (d.permissions) {
    perm = Object.entries(d.permissions).map(([pk, p]) => {
      const ok = p && p.ok;
      const t = ok ? '開啟' : p && p.since ? `${when(p.since)} 被關閉` : '沒有開啟';
      return `<div class="perm"><span class="lt ${ok ? 'good' : 'crit'}">${ok ? '✓' : '✕'}</span><b>${esc(PERM_NAMES[pk] || pk)}</b><span class="${ok ? 'muted' : ''}" style="${ok ? '' : 'color:var(--crit-ink);font-weight:600'}">${t}</span></div>`;
    }).join('') + flag(d.autostart, '開機自動啟動', '已開啟', '沒有開啟') + flag(d.password_set, '密碼鎖', '已設定', '沒有設定') + '<p class="muted" style="font-size:12px;margin:8px 0 0">macOS 需要這 3 項權限。被關掉時會立刻出現在告警。</p>';
  } else if (d.os_family === 'macos') {
    perm = '<div class="perm"><span class="lt idle">–</span><b>macOS 權限</b><span class="muted">還沒收到回報</span></div>' + flag(d.autostart, '開機自動啟動', '已開啟', '沒有開啟') + flag(d.password_set, '密碼鎖', '已設定', '沒有設定');
  } else {
    perm = '<div class="perm"><span class="lt good">✓</span><b>Windows 不需要另外授權</b></div>' + flag(d.autostart, '開機自動啟動', '已開啟', '沒有開啟') + flag(d.password_set, '密碼鎖', '已設定', '沒有設定');
  }
  /* 上傳 */
  const up = (d.recent_uploads || []).slice(0, 8).map(u => {
    const r = u.status === 'complete' ? `<span class="pill good">${esc(u.note || '成功')}</span>` : u.status === 'partial' ? `<span class="pill info">傳輸中${u.note ? '：' + esc(u.note) : ''}</span>` : `<span class="pill crit">失敗${u.note ? '：' + esc(u.note) : ''}</span>`;
    return `<tr><td class="nowrap">${when(u.at)}${esc(localSuffix(u.at, off))}</td><td class="n">${u.status === 'failed' && !u.bytes ? '—' : fmtSize(u.bytes)}</td><td>${r}</td></tr>`;
  }).join('');
  const evs = (d.events_today || []).slice().sort((a, b) => b.at - a.at);
  const dis = online ? '' : ' disabled title="這台現在不在線，開機後才收得到指令"';
  const pauseKind = d.paused ? 'resume' : 'pause';
  const verTxt = !d.app_version ? '—' : !latest || cmpVer(d.app_version, latest) >= 0 ? esc(d.app_version) : `<span class="pill warn">${esc(d.app_version)}，最新是 ${esc(latest)}</span>`;
  const cfgNote = d.config_version != null && d.config_version_reported != null && d.config_version_reported < d.config_version
    ? `<span class="pill info nodot" data-tip="後台的設定已經更新（第 ${d.config_version} 版），這台目前回報的是第 ${d.config_version_reported} 版，下一次心跳會套用。">設定待套用</span>` : '';
  const rawOpen = !!($('details.raw', sec) && $('details.raw', sec).open);
  const keepDl = $('#dvDl', sec);
  sec.innerHTML = `
    <a class="back" href="#overview">← 回到裝置總覽</a>
    <div class="card dhead">
      <div>
        <div class="dname">${esc(d.label)}<span>${esc(d.user_name)} · ${esc(d.dept || '—')}</span></div>
        <div class="dmeta"><span>${esc(coShort(d.company_id))}</span><span>${esc(d.os || osLong(d))}</span>${d.hostname ? `<span>${esc(d.hostname)}</span>` : ''}<span>版本 ${verTxt}</span>${off !== S.tz ? `<span>當地時間 ${hm(now, off)}</span>` : ''}${d.paused ? '<span class="pill warn">已暫停錄製</span>' : ''}${cfgNote}</div>
      </div>
      <div class="dh-r">${statePill(d)}<small>${esc(stateSub(d))}</small></div>
    </div>
    <div class="actions">
      <button class="btn" data-act="cmd" data-v="upload_now"${dis}>要求立即上傳</button>
      <button class="btn" data-act="cmd" data-v="recheck"${dis}>重新做一次功能檢查</button>
      <button class="btn" data-act="cmd" data-v="${pauseKind}"${dis}>${CMD[pauseKind]}</button>
      ${d.detached_at ? '' : `<a class="btn" href="#settings/device:${d.id}">這台的設定 →</a>`}
    </div>
    <div class="stack">
      <div class="card">
        <h2>今天的在線時間軸</h2>
        <div class="lg" style="margin-bottom:10px">${SEG_LEGEND}<span class="k muted">黑線＝現在</span></div>
        ${strip(d.segments, true, now)}<div class="axis">${axis}</div>
      </div>
      <div class="grid2">
        <div class="card flush"><div style="padding:16px 18px 4px"><h2 style="margin-bottom:4px">六項檢查</h2><p class="muted" style="margin:0 0 8px;font-size:12.5px">電腦報「最後成功時間＋數量」，後台用這兩個數字判斷顏色。</p></div>
          <div class="tbl-wrap"><table class="tbl" style="min-width:620px"><thead><tr><th>項目</th><th>狀態</th><th class="n">最後成功</th><th class="n">最近 1 小時</th><th>後台怎麼判斷</th></tr></thead><tbody>${chkRows}</tbody></table></div></div>
        <div class="card"><h2>權限與安裝</h2>${keyLine}${perm}</div>
      </div>
      <div class="grid2">
        <div class="card">
          <h2>上傳</h2>
          <dl class="kv"><dt>上傳規則</dt><dd>${esc(ruleText(set))}${d.detached_at ? '' : ` <a href="#settings/device:${d.id}" style="font-size:12px">改設定</a>`}</dd>
            <dt>還在電腦上</dt><dd>${d.backlog_mb == null ? (d.state === 'lost' ? '不明（失聯中）' : '不明') : fmtMBv(d.backlog_mb)}</dd>
            <dt>下一次上傳</dt><dd>${esc(nextUpText(d, off))}</dd>
            <dt>今天已上傳</dt><dd>${fmtSize(d.today_bytes || 0)} · 最近 7 天平均每天 ${fmtSize(d.avg7_bytes || 0)}</dd></dl>
          <h3 style="margin-top:14px">最近幾次上傳</h3>
          <div class="tbl-wrap"><table class="tbl"><thead><tr><th>時間</th><th class="n">大小</th><th>結果</th></tr></thead><tbody>${up || '<tr><td colspan="3" class="empty">還沒有上傳紀錄</td></tr>'}</tbody></table></div>
        </div>
        <div class="card"><h2>今天的事件</h2>
          <ul class="evl">${evs.map(e => `<li><time>${hm(e.at)}</time><span>${evtPill(e.type).replace('class="pill', 'style="margin-right:6px" class="pill')}<b>${esc(e.title)}</b><br><span class="muted">${esc(e.text)}</span></span></li>`).join('') || '<li><span></span><span class="muted">今天沒有事件</span></li>'}</ul>
          <button class="linkbtn" style="font-size:12.5px;margin-top:6px" data-act="dev-events" data-v="${d.id}">看這台的全部事件紀錄 →</button>
        </div>
      </div>
      <div class="grid2">
        <div class="card" id="dvDl"></div>
        <div class="card flush"><div style="padding:16px 18px 4px"><h2 style="margin-bottom:4px">遠端指令</h2><p class="muted" style="margin:0 0 8px;font-size:12.5px">按上面的按鈕送出；指令跟著心跳送到電腦，電腦做完會回報結果。</p></div>
          <div class="tbl-wrap"><table class="tbl"><thead><tr><th>送出</th><th>指令</th><th>結果</th></tr></thead><tbody>${cmdRows(d.commands, hb)}</tbody></table></div></div>
      </div>
      <details class="card raw"${rawOpen ? ' open' : ''}><summary>最近一次收到的心跳原始內容（給工程師參考）</summary><pre>${d.last_heartbeat_raw ? esc(JSON.stringify(d.last_heartbeat_raw, null, 2)) : '還沒有收到心跳。'}</pre></details>
    </div>`;
  if (keepDl) $('#dvDl', sec).replaceWith(keepDl); else drawDl();
}
ACT.cmd = async (t, kind) => {
  const d = dv.d; if (!d) return;
  await busy(t, async () => {
    try {
      await api(`/devices/${d.id}/commands`, { method: 'POST', body: { kind } });
      toast(`已送出「${CMD[kind]}」。${d.label} 會在下一次心跳（${(d.settings && d.settings.hb) || 1} 分鐘內）收到。`);
    } catch (e) {
      if (isRedirectErr(e)) return;
      toast(e.code === 'device_offline' ? `${d.label} 現在不在線，開機後才收得到指令。` : e.message, 6000);
    }
  });
  try { await POLL.device(); } catch (e) { /* ignore */ }
};
ACT['dev-events'] = (t, v) => { ev.device = parseInt(v, 10); ev.type = 'all'; ev.rows = null; go('events'); };

/* ======================================================================
   告警 #alerts
   ====================================================================== */
const al = { tab: 'open', open: null, closed: null, scope: null, rules: null, base: null };
RESETS.push(() => Object.assign(al, { tab: 'open', open: null, closed: null, scope: null, rules: null, base: null }));
const RULE_SHORT = { lost: '失聯', perm: '權限被關閉', silent: '有人在用電腦，某一項卻沒記到或偏少', backlog: '待上傳積壓', quit: '有人用密碼退出軟體', version: '版本落後最新版', noboot: '上班日整天沒開機', disk: '伺服器硬碟快滿' };
const ITEM_NAME = { perm: '權限', input: '鍵鼠', shot: '截圖', app: '應用識別', url: '網址', file: '文件' };
const encQ = encodeURIComponent;

PAGES.alerts = async (arg, live) => {
  const sec = $('#page-alerts');
  if (!al.scope) al.scope = S.isPlat ? 'all' : 'company:' + S.me.user.company_id;
  if (al.open) drawAlerts(); else sec.innerHTML = loadingHtml();
  const [o, c, r, base] = await Promise.all([
    api('/alerts?status=open'), api('/alerts?status=closed'),
    api('/alert-rules?scope=' + encQ(al.scope)),
    al.scope !== 'all' ? api('/alert-rules?scope=all').catch(() => null) : null,
    ensureOverview().catch(() => null),
  ]);
  if (!live()) return;
  al.open = o || []; al.closed = c || []; al.rules = r; al.base = al.scope === 'all' ? r : base;
  setBadge(al.open.length);
  drawAlerts();
};
function thLabel(v, unit) {
  if (unit === 'min') return v >= 60 && v % 60 === 0 ? `${v / 60} 小時` : `${v} 分鐘`;
  if (unit === 'MB') return v >= 1000 && v % 1000 === 0 ? `${v / 1000} GB` : `${v} MB`;
  return String(v);
}
function alertItem(a) {
  const sev = a.severity === 'crit' ? 'crit' : 'warn';
  const open = a.closed_at == null;
  const rule = (RULE_SHORT[a.rule] || a.rule) + (a.item && ITEM_NAME[a.item] && a.rule === 'silent' ? `（${ITEM_NAME[a.item]}）` : '');
  return `<div class="alert">
      <span class="lt ${sev}" style="margin-top:2px">${ST[sev][0]}</span>
      <div>
        <div class="hd"><span><span class="pill ${sev} nodot" style="margin-right:8px">${sev === 'crit' ? '嚴重' : '注意'}</span><span class="ttl">${esc(a.title)}</span></span><span class="meta">${when(a.since)} 起${open ? '' : ` · ${when(a.closed_at)} 結束`}</span></div>
        <div class="dv">${a.scope === 'server' ? '伺服器（只有平台管理員看得到）' : `${esc(a.device_label)} ${esc(a.user_name || '')} · ${esc(coShort(a.company_id))}`}</div>
        ${a.body ? `<p>${esc(a.body)}</p>` : ''}
        <div class="meta">規則：${esc(rule)}${a.closed_reason ? ` · <b style="color:var(--good-ink)">${esc(a.closed_reason)}</b>` : ''}</div>
        <div class="ops">${a.device_id != null ? `<a class="btn sm" href="#device/${a.device_id}">查看這台電腦</a>` : a.scope === 'server' ? '<a class="btn sm" href="#server">查看伺服器資訊</a>' : ''}${open ? `<button class="btn sm" data-act="alert-done" data-v="${a.id}">標為已處理</button>` : ''}</div>
      </div></div>`;
}
function rulesHtml() {
  const R = al.rules;
  if (!R) return '<h2>什麼情況要告警</h2>' + loadingHtml();
  const editable = R.editable !== false, isCo = al.scope !== 'all';
  const dis = editable ? '' : ' disabled';
  const scopeSel = S.isPlat && companies().length
    ? `<select data-rule-scope aria-label="套用範圍" style="width:auto;max-width:100%;margin:0 0 6px">${[['all', '全部電腦（平台預設）'], ...companies().map(c => ['company:' + c.id, c.short])].map(([v, l]) => `<option value="${esc(v)}"${v === al.scope ? ' selected' : ''}>${esc(l)}</option>`).join('')}</select>` : '';
  const sub = isCo ? (S.isPlat ? '只影響這家公司的電腦。沒改過的規則跟著平台預設。' : '只影響你們公司的電腦。沒改過的規則跟著平台預設（由平台管理員設定）。')
    : '所有公司都跟著這裡，除非那家公司自己改過。';
  const rows = (R.rules || []).map(r => {
    const opts = r.options && r.options.length
      ? ` <select data-rule-v="${esc(r.key)}" aria-label="門檻"${dis}>${r.options.map(o => `<option value="${o}"${o === r.threshold ? ' selected' : ''}>${thLabel(o, r.unit)}</option>`).join('')}</select>`
      : r.note ? ` <span class="muted">（${esc(r.note)}）</span>` : '';
    const src = !isCo ? '' : r.source === 'company'
      ? `<span class="src-tag own">${S.isPlat ? '這家公司自訂' : '你們公司自訂'}${editable && al.base ? ` · <button class="linkbtn" data-act="rule-reset" data-v="${esc(r.key)}">恢復平台預設</button>` : ''}</span>`
      : '<span class="src-tag">跟著平台預設</span>';
    return `<div class="rule">
      <label class="sw"><input type="checkbox" data-rule="${esc(r.key)}"${r.on ? ' checked' : ''}${dis} aria-label="${esc(r.label)}"><span></span></label>
      <span>${esc(r.label)}${opts}${src}</span>
      <span class="pill ${r.severity === 'crit' ? 'crit' : 'warn'} nodot">${r.severity === 'crit' ? '嚴重' : '注意'}</span></div>`;
  }).join('');
  const diskRow = S.isPlat && al.scope === 'all' ? `<div class="rule">
      <label class="sw"><input type="checkbox" checked disabled aria-label="伺服器硬碟快滿"><span></span></label>
      <span>伺服器硬碟剩不到 20 GB 或 10%（取較大者） <span class="muted">（固定開啟，只有平台管理員看得到）</span></span>
      <span class="pill crit nodot">嚴重</span></div>` : '';
  return `<h2>什麼情況要告警${S.isPlat ? '' : `（${esc(coName(S.me.user.company_id))}）`}</h2>${scopeSel}
    <p class="muted" style="font-size:12.5px;margin:0 0 6px">${sub}</p>${rows}${diskRow}
    ${editable ? '' : '<p class="muted" style="font-size:12.5px;margin:10px 0 0">這一層由平台管理員設定，這裡只能看。</p>'}
    <p class="muted" style="font-size:12.5px;margin:12px 0 0;line-height:1.6">告警只顯示在這個後台：側邊欄「告警」旁的紅色數字，就是還沒處理的數量。狀況解除後會自動結束。</p>`;
}
function drawAlerts() {
  const open = al.open || [], done = al.closed || [];
  const rank = a => a.severity === 'crit' ? 0 : 1;
  const list = al.tab === 'open' ? open.slice().sort((a, b) => rank(a) - rank(b) || b.since - a.since) : done.slice().sort((a, b) => (b.closed_at || 0) - (a.closed_at || 0));
  $('#page-alerts').innerHTML = `
    <div class="al-grid">
      <div class="card">
        <div class="toolbar" style="justify-content:space-between">
          <div class="seg"><button class="${al.tab === 'open' ? 'on' : ''}" data-act="alert-tab" data-v="open">未處理 ${open.length}</button><button class="${al.tab === 'closed' ? 'on' : ''}" data-act="alert-tab" data-v="closed">已結束 ${done.length}</button></div>
          <span class="muted" style="font-size:12.5px">嚴重 ${open.filter(a => a.severity === 'crit').length} · 注意 ${open.filter(a => a.severity !== 'crit').length}</span>
        </div>
        ${list.map(alertItem).join('') || `<div class="empty">${al.tab === 'open' ? '沒有未處理的告警 🎉' : '最近 30 天沒有已結束的告警'}</div>`}
        ${al.tab === 'closed' && done.length ? '<p class="muted" style="font-size:12px;margin:8px 0 0">只顯示最近 30 天。</p>' : ''}
      </div>
      <div class="stack">
        <div class="card" id="rulesCard">${rulesHtml()}</div>
      </div>
    </div>`;
}
ACT['alert-tab'] = (t, v) => { al.tab = v; drawAlerts(); };
ACT['alert-done'] = async (t, v) => {
  await busy(t, async () => {
    await api(`/alerts/${v}/close`, { method: 'POST' });
    toast('已標為已處理');
    const [o, c] = await Promise.all([api('/alerts?status=open'), api('/alerts?status=closed')]);
    al.open = o || []; al.closed = c || []; setBadge(al.open.length);
    if (S.page === 'alerts') drawAlerts();
  });
};
function rulesBody(key, val) {
  const out = {}, isCo = al.scope !== 'all';
  for (const r of al.rules.rules) {
    if (r.key === key) continue;
    if (!isCo || r.source === 'company') out[r.key] = { on: !!r.on, threshold: r.threshold == null ? null : r.threshold };
  }
  if (val) out[key] = val;
  else if (al.base) { const b = al.base.rules.find(x => x.key === key); if (b) out[key] = { on: !!b.on, threshold: b.threshold == null ? null : b.threshold }; }
  return { rules: out };
}
async function putRules(key, val, okMsg) {
  try {
    const r = await api('/alert-rules?scope=' + encQ(al.scope), { method: 'PUT', body: rulesBody(key, val) });
    al.rules = r; if (al.scope === 'all') al.base = r;
    toast(okMsg);
  } catch (e) { if (!isRedirectErr(e)) toastErr(e); }
  const c = $('#rulesCard'); if (c && S.page === 'alerts') c.innerHTML = rulesHtml();
}
const ruleOf = k => al.rules && al.rules.rules.find(r => r.key === k);
CHANGE.push(el => {
  if (el.dataset.rule) { const r = ruleOf(el.dataset.rule); if (r) putRules(r.key, { on: el.checked, threshold: r.threshold == null ? null : r.threshold }, el.checked ? '已開啟這條告警規則' : '已關閉這條告警規則'); return true; }
  if (el.dataset.ruleV) { const r = ruleOf(el.dataset.ruleV); if (r) putRules(r.key, { on: !!r.on, threshold: Number(el.value) }, '已更新告警門檻'); return true; }
  if (el.matches('[data-rule-scope]')) {
    al.scope = el.value; al.rules = null;
    const c = $('#rulesCard'); if (c) c.innerHTML = rulesHtml();
    Promise.all([api('/alert-rules?scope=' + encQ(al.scope)), al.scope !== 'all' ? api('/alert-rules?scope=all') : null])
      .then(([r, b]) => { al.rules = r; al.base = al.scope === 'all' ? r : b; const c2 = $('#rulesCard'); if (c2 && S.page === 'alerts') c2.innerHTML = rulesHtml(); })
      .catch(e => { if (!isRedirectErr(e)) toastErr(e); });
    return true;
  }
  return false;
});
ACT['rule-reset'] = (t, v) => putRules(v, null, '已恢復成平台預設');

/* ======================================================================
   上傳量 #uploads
   ====================================================================== */
const up = { range: '24h', d24: null, d14: null };
RESETS.push(() => Object.assign(up, { range: '24h', d24: null, d14: null }));
PAGES.uploads = async (arg, live) => {
  if (up.d24 && up.d14) drawUploads(); else $('#page-uploads').innerHTML = loadingHtml();
  const [a, b] = await Promise.all([api('/uploads?range=24h'), api('/uploads?range=14d'), ensureOverview().catch(() => null)]);
  if (!live()) return;
  up.d24 = a; up.d14 = b; drawUploads();
};
function roundTop(x, y, w, h, r) { r = Math.min(r, h, w / 2); return `M${x},${y + h}V${y + r}Q${x},${y} ${x + r},${y}H${x + w - r}Q${x + w},${y} ${x + w},${y + r}V${y + h}Z`; }
function niceScale(top, n = 4) {
  if (!(top > 0)) return null;
  const raw = top / n, mag = Math.pow(10, Math.floor(Math.log10(raw))), f = raw / mag;
  const step = (f <= 1 ? 1 : f <= 2 ? 2 : f <= 2.5 ? 2.5 : f <= 5 ? 5 : 10) * mag;
  return { max: Math.ceil(top / step - 1e-9) * step, step };
}
function stackChart(rows, max, step, tick, aria) {
  const W = 1000, H = 280, pl = 64, pr = 8, pt = 12, pb = 44;
  const iw = W - pl - pr, ih = H - pt - pb, band = iw / Math.max(1, rows.length), bw = Math.min(24, band * 0.5);
  const y = v => pt + ih - v / max * ih;
  let s = `<svg viewBox="0 0 ${W} ${H}" class="chart" role="img" aria-label="${esc(aria)}">`;
  for (let i = 0; i * step <= max + step * 1e-6; i++) { const t = i * step; s += `<line x1="${pl}" x2="${W - pr}" y1="${y(t)}" y2="${y(t)}" class="${t ? 'grid' : 'base'}"/><text x="${pl - 8}" y="${y(t) + 4}" class="ytick">${tick(t)}</text>`; }
  rows.forEach((r, i) => {
    const cx = pl + band * i + band / 2, x = cx - bw / 2;
    s += `<g class="col" data-tip="${esc(r.tip)}"><rect x="${pl + band * i}" y="${pt}" width="${band}" height="${ih}" class="hit"/>`;
    const parts = r.vals.map((v, j) => [j, v / max * ih]).filter(p => p[1] > 0.5);
    let top = y(0);
    parts.forEach(([j, h], n) => {
      const yt = top - h;
      s += n === parts.length - 1 ? `<path d="${roundTop(x, yt, bw, h, 4)}" class="bar s${j % 6}"/>` : `<rect x="${x}" y="${yt}" width="${bw}" height="${h}" class="bar s${j % 6}"/>`;
      top = yt - 2;
    });
    s += `<text x="${cx}" y="${H - pb + 17}" class="xtick">${esc(r.l1)}</text>${r.l2 ? `<text x="${cx}" y="${H - pb + 31}" class="xtick">${esc(r.l2)}</text>` : ''}</g>`;
  });
  return s + '</svg>';
}
const gbNum = b => { const g = b / GB; return g < 10 ? g.toFixed(2) : g < 100 ? g.toFixed(1) : nf(Math.round(g)); };
/* KPI value: GB like the demo, but plain MB while it is still under 1 GB (avoids "0.00 GB") */
const kpiSize = (b, d = 2) => b < GB ? `${nf(Math.round((b || 0) / MB))}<small>MB</small>` : `${(b / GB).toFixed(d)}<small>GB</small>`;
function uploadSeries(buckets) {
  const ids = new Set(companies().map(c => String(c.id)));
  for (const b of buckets || []) for (const k of Object.keys(b.by_company || {})) ids.add(String(k));
  if (!S.isPlat) { ids.clear(); ids.add(String(S.me.user.company_id)); }
  return [...ids].sort((a, b) => Number(a) - Number(b)).map(id => ({ id, short: coShort(Number(id)), name: coName(Number(id)) || coShort(Number(id)) }));
}
function diskKpi(disk) {
  if (!disk) return '';
  if (disk.total_bytes == null || disk.free_bytes == null) {
    return `<div class="kpi"><div class="l">伺服器硬碟</div><div class="v">${kpiSize(disk.uploads_bytes || 0)}</div><div class="s">你們公司存在伺服器上的資料</div></div>`;
  }
  const used = Math.max(0, disk.total_bytes - disk.free_bytes), upl = Math.min(used, disk.uploads_bytes || 0), other = used - upl;
  const freePct = disk.total_bytes ? disk.free_bytes / disk.total_bytes : 1;
  const cls = disk.low ? 'crit' : freePct < 0.15 ? 'warn' : '';
  const pct = v => (disk.total_bytes ? v / disk.total_bytes * 100 : 0).toFixed(2);
  return `<div class="kpi" data-tip="${esc(`硬碟共 ${fmtSize(disk.total_bytes)}\n上傳的資料 ${fmtSize(upl)}\n其他檔案 ${fmtSize(other)}\n剩下 ${fmtSize(disk.free_bytes)}（${Math.round(freePct * 100)}%）`)}"><div class="l">伺服器硬碟</div><div class="v ${cls}">${gbNum(disk.free_bytes)}<small>GB 可用</small></div>
    <div class="sbar"><span style="width:${pct(upl)}%;background:var(--s-a)"></span><span style="width:${pct(other)}%;background:var(--axis)"></span></div>
    <div class="s">共 ${fmtSize(disk.total_bytes)} · 上傳資料 ${fmtSize(upl)}</div></div>`;
}
function drawUploads() {
  const isH = up.range === '24h', D = isH ? up.d24 : up.d14, now = up.d24.now || nowU();
  const ser = uploadSeries((up.d24.buckets || []).concat(up.d14.buckets || []));
  const many = ser.length > 1;
  const unit = isH ? MB : GB;
  const fv = v => isH ? nf(Math.round(v)) + ' MB' : v.toFixed(2) + ' GB';
  const buckets = D.buckets || [];
  const rows = buckets.map((b, i) => {
    const last = i === buckets.length - 1, p = tparts(b.start);
    const vals = ser.map(s => ((b.by_company || {})[s.id] || 0) / unit);
    let l1, l2, whenTxt;
    if (isH) {
      l1 = pad2(p.h); l2 = last ? '現在' : (p.h === 0 || (i === 0 && p.h <= 20)) ? mdw(b.start) : '';
      whenTxt = `${mdw(b.start)} ${hm(b.start)}–${last ? hm(now) + '（進行中）' : hm(b.end)}`;
    } else {
      l1 = md(b.start); l2 = last ? '今天' : '週' + WD[p.wd];
      whenTxt = `${mdw(b.start)}${last ? ` 今天，到 ${hm(now)}` : ''}`;
    }
    const sum = vals.reduce((a, v) => a + v, 0);
    const lines = [whenTxt, ...ser.map((s, j) => `${s.short} ${fv(vals[j])}`)];
    if (many) lines.push(`合計 ${fv(sum)}`);
    return { l1, l2, vals, sum, when: whenTxt, tip: lines.join('\n') };
  });
  const top = Math.max(0, ...rows.map(r => r.sum));
  const sc = niceScale(top) || (isH ? { max: 100, step: 25 } : { max: 1, step: 0.25 });
  const tick = isH ? t => `${Number.isInteger(t) ? nf(t) : +t.toFixed(2)} MB` : t => `${+t.toFixed(2)} GB`;
  const chart = stackChart(rows, sc.max, sc.step, tick, isH ? '近 24 小時每小時上傳量' : '近 14 天每天上傳量');
  /* KPIs */
  const devs = up.d24.devices || [];
  const today = devs.reduce((s, d) => s + (d.today_bytes || 0), 0);
  const blDevs = devs.filter(d => (d.backlog_mb || 0) > 0);
  const backlog = devs.reduce((s, d) => s + (d.backlog_mb || 0), 0);
  const per14 = ser.map((s, j) => (up.d14.buckets || []).reduce((a, b) => a + ((b.by_company || {})[s.id] || 0), 0));
  const total14 = per14.reduce((a, v) => a + v, 0);
  const upDays = (up.d14.buckets || []).slice(0, -1).filter(b => Object.values(b.by_company || {}).some(v => v > 0)).length;
  const avgDay = upDays ? (up.d14.buckets || []).slice(0, -1).reduce((a, b) => a + Object.values(b.by_company || {}).reduce((x, y) => x + y, 0), 0) / upDays : 0;
  const withAvg = devs.filter(d => (d.avg7_bytes || 0) > 0);
  const perPerson = withAvg.length ? withAvg.reduce((s, d) => s + d.avg7_bytes, 0) / withAvg.length / MB : null;
  const legend = many ? `<div class="lg">${ser.map((s, j) => `<span class="k"><i style="background:var(--s-${'abcdef'[j % 6]})"></i>${esc(s.short)}</span>`).join('')}</div>` : '';
  const devRows = devs.slice().sort(byLabel).map(d => {
    const off = coOff(d.company_id), c = d.settings || {};
    return `<tr class="click" data-act="open-dev" data-v="${d.id}" tabindex="0"><td class="who"><b>${esc(d.label)}</b><small>${esc(d.user_name)}</small></td><td class="nowrap">${esc(coShort(d.company_id))}</td><td class="nowrap">${esc(ruleText(c))}</td><td class="nowrap">${d.last_upload_at ? when(d.last_upload_at) + esc(localSuffix(d.last_upload_at, off)) : '<span class="muted">—</span>'}</td><td class="nowrap">${esc(nextUpText(d, off))}</td><td class="n">${fmtSize(d.today_bytes || 0)}</td><td class="n">${backlogCell(Object.assign({ backlog_threshold_mb: (S.dev[d.id] || {}).backlog_threshold_mb }, d))}</td><td class="n">${fmtSize(d.avg7_bytes || 0)}</td></tr>`;
  }).join('');
  const titleSuffix = S.isPlat ? '' : ` · ${esc(coShort(S.me.user.company_id))}`;
  $('#page-uploads').innerHTML = `
    <div class="kpis">
      <div class="kpi"><div class="l">今天已上傳</div><div class="v">${kpiSize(today)}</div><div class="s">到 ${hm(now)} 為止</div></div>
      <div class="kpi"><div class="l">還在電腦上、等上傳</div><div class="v">${kpiSize(backlog * MB)}</div><div class="s">${!devs.length ? '還沒有電腦' : blDevs.length ? `${blDevs.length} 台還有資料沒傳完` : '全部都傳完了'}</div></div>
      <div class="kpi"><div class="l">近 14 天合計</div><div class="v">${kpiSize(total14, 1)}</div><div class="s">${!total14 ? '還沒有上傳紀錄' : many ? ser.slice(0, 3).map((s, j) => `${esc(s.name)} ${fmtSize(per14[j])}`).join(' · ') + (ser.length > 3 ? ' …' : '') : upDays ? `有上傳的日子平均每天 ${fmtSize(avgDay)}` : '今天以前還沒有上傳紀錄'}</div></div>
      <div class="kpi"><div class="l">每人每個上班日</div><div class="v">${perPerson == null ? '—' : '≈ ' + nf(Math.max(10, Math.round(perPerson / 10) * 10))}<small>MB</small></div><div class="s">${withAvg.length ? `${withAvg.length} 台電腦最近 7 天的平均` : '還沒有足夠的資料'}</div></div>
      ${diskKpi(up.d24.disk)}
    </div>
    <div class="stack">
      <div class="card">
        <div style="display:flex;justify-content:space-between;gap:10px 16px;flex-wrap:wrap;align-items:center;margin-bottom:12px"><h2 style="margin:0">${isH ? '近 24 小時上傳量（每小時）' : '近 14 天上傳量（每天）'}${titleSuffix}</h2>
          <div style="display:flex;gap:10px 18px;flex-wrap:wrap;align-items:center">${legend}
          <div class="seg"><button class="${isH ? 'on' : ''}" data-act="up-range" data-v="24h">近 24 小時</button><button class="${isH ? '' : 'on'}" data-act="up-range" data-v="14d">近 14 天</button></div></div></div>
        <div class="chart-wrap">${chart}</div>
        <p class="muted" style="font-size:12.5px;margin:6px 0 0">${isH ? `每根柱子是那一小時（${tzName(S.tz)}）伺服器收到的資料量。各公司的上傳時段和間隔不同，可以在「<a href="#settings">遠端設定</a>」調整。` : `每根柱子是那一天（${tzName(S.tz)}）伺服器收到的資料量。`}</p>
        <details class="tv"><summary>用表格看</summary><div class="tbl-wrap"><table class="tbl" style="margin-top:8px"><thead><tr><th>${isH ? '時段' : '日期'}</th>${ser.map(s => `<th class="n">${esc(s.name)}</th>`).join('')}${many ? '<th class="n">合計</th>' : ''}</tr></thead><tbody>${rows.map(r => `<tr><td>${esc(r.when)}</td>${r.vals.map(v => `<td class="n">${fv(v)}</td>`).join('')}${many ? `<td class="n">${fv(r.sum)}</td>` : ''}</tr>`).join('')}</tbody></table></div></details>
      </div>
      <div class="card flush">
        <div style="padding:16px 18px 6px;display:flex;justify-content:space-between;gap:8px;flex-wrap:wrap;align-items:baseline"><h2 style="margin:0">每台電腦</h2><a href="#settings" style="font-size:12.5px">改上傳規則 →</a></div>
        <div class="tbl-wrap"><table class="tbl wide"><thead><tr><th>電腦</th><th>客戶</th><th>上傳規則</th><th>上次上傳</th><th>下次上傳</th><th class="n">今天已上傳</th><th class="n">還在電腦上</th><th class="n">7 天平均／天</th></tr></thead><tbody>${devRows || '<tr><td colspan="8" class="empty">還沒有電腦</td></tr>'}</tbody></table></div>
      </div>
    </div>`;
}
ACT['up-range'] = (t, v) => { up.range = v; drawUploads(); };

/* ======================================================================
   事件紀錄 #events
   ====================================================================== */
const EV_LIMIT = 200;
const ev = { type: 'all', device: null, rows: null, more: false, seq: 0, loadingMore: false };
RESETS.push(() => Object.assign(ev, { type: 'all', device: null, rows: null, more: false, loadingMore: false }));
PAGES.events = async (arg, live) => {
  drawEvents();
  ensureOverview().catch(() => null);
  await loadEvents(false, live);
};
async function loadEvents(append, live) {
  const seq = ++ev.seq;
  const q = new URLSearchParams({ limit: String(EV_LIMIT) });
  if (ev.type !== 'all') q.set('type', ev.type);
  if (ev.device) q.set('device_id', String(ev.device));
  if (append && ev.rows && ev.rows.length) q.set('before_id', String(ev.rows[ev.rows.length - 1].id));
  if (!append) { ev.rows = null; drawEvents(); }
  const rows = await api('/events?' + q.toString());
  if (seq !== ev.seq || (live && !live()) || S.page !== 'events') return;
  ev.rows = append ? (ev.rows || []).concat(rows || []) : (rows || []);
  ev.more = (rows || []).length >= EV_LIMIT;
  drawEvents();
}
function evDevCell(e) {
  if (e.device_id != null) {
    const d = S.dev[e.device_id];
    return `<a href="#device/${e.device_id}">${esc(e.device_label || (d && d.label) || '#' + e.device_id)}${d ? ' ' + esc(d.user_name) : ''}</a>`;
  }
  return e.company_id != null ? esc(coShort(e.company_id)) : '後台';
}
function drawEvents() {
  const sec = $('#page-events');
  const types = [['all', '全部'], ...Object.entries(EVT).map(([k, v]) => [k, v[0]])];
  const devName = ev.device ? (S.dev[ev.device] ? `${S.dev[ev.device].label} ${S.dev[ev.device].user_name}` : `電腦 #${ev.device}`) : '';
  let body;
  if (ev.rows == null) body = '<tr><td colspan="5" class="empty">載入中…</td></tr>';
  else body = ev.rows.map(e => `<tr><td class="nowrap num">${when(e.at)}</td><td class="nowrap">${evDevCell(e)}</td><td>${evtPill(e.type)}</td><td class="nowrap"><b>${esc(e.title)}</b></td><td style="color:var(--ink-2)">${esc(e.text)}${e.actor && !String(e.text || '').includes(e.actor) ? `<span class="cell-sub">由 ${esc(e.actor)}</span>` : ''}</td></tr>`).join('') || '<tr><td colspan="5" class="empty">沒有這類事件</td></tr>';
  sec.innerHTML = `
    <div class="toolbar"><div class="chipset">${types.map(([k, l]) => `<button class="${ev.type === k ? 'on' : ''}" data-act="ev-type" data-v="${k}">${l}</button>`).join('')}</div>
      ${ev.device ? `<span class="filter-chip">只看 ${esc(devName)}<button data-act="ev-clear-dev" aria-label="取消只看這台">×</button></span>` : ''}</div>
    <div class="card flush"><div class="tbl-wrap"><table class="tbl" style="min-width:720px"><thead><tr><th>時間</th><th>電腦</th><th>類型</th><th>事件</th><th>內容</th></tr></thead><tbody>${body}</tbody></table></div>
      ${ev.rows && ev.more ? `<div class="more"><button class="btn" data-act="ev-more"${ev.loadingMore ? ' disabled' : ''}>${ev.loadingMore ? '載入中…' : '載入更早的事件'}</button></div>` : ''}
      ${ev.rows && ev.rows.length && !ev.more ? '<div class="more muted" style="font-size:12.5px">已經是最早的事件了</div>' : ''}
    </div>`;
}
ACT['ev-type'] = (t, v) => { ev.type = v; loadEvents(false).catch(e => { if (!isRedirectErr(e)) toastErr(e); }); };
ACT['ev-clear-dev'] = () => { ev.device = null; loadEvents(false).catch(e => { if (!isRedirectErr(e)) toastErr(e); }); };
ACT['ev-more'] = async () => {
  ev.loadingMore = true; drawEvents();
  try { await loadEvents(true); } finally { ev.loadingMore = false; if (S.page === 'events') drawEvents(); }
};

/* ======================================================================
   伺服器資訊 #server
   ====================================================================== */
PAGES.server = async (arg, live) => {
  const sec = $('#page-server');
  if (S.server) drawServer(); else sec.innerHTML = loadingHtml();
  const s = await api('/server');
  if (!live()) return;
  S.server = s; drawServer();
};
function drawServer() {
  const s = S.server, now = nowU();
  const years = s.cert_not_after ? (s.cert_not_after - now) / (365.25 * 86400) : null;
  const left = years == null ? '' : years >= 1 ? `（還有 ${Math.floor(years)} 年）` : years > 0 ? `（剩 ${Math.ceil(years * 365)} 天）` : '（已過期）';
  const copyRow = (txt, cls = 'mono') => `<span style="display:flex;gap:8px;align-items:center;flex-wrap:wrap"><span class="${cls}">${esc(txt)}</span><button class="btn sm" data-act="copy" data-v="${esc(txt)}">複製</button></span>`;
  let disk = '';
  const dk = s.disk;
  if (dk && dk.total_bytes != null && dk.free_bytes != null) {
    const used = Math.max(0, dk.total_bytes - dk.free_bytes), upl = Math.min(used, dk.uploads_bytes || 0), other = used - upl;
    const pct = v => (dk.total_bytes ? v / dk.total_bytes * 100 : 0).toFixed(2);
    const freePct = dk.total_bytes ? dk.free_bytes / dk.total_bytes : 1;
    const thr = dk.alert_threshold_bytes;
    const status = dk.low
      ? `<p class="inline-note" style="color:var(--crit-ink)"><b>剩下的空間低於警戒線 ${fmtSize(thr)}</b>，已在「<a href="#alerts">告警</a>」發出「伺服器硬碟空間不足」${dk.alert && dk.alert.since ? `（${when(dk.alert.since)} 起）` : ''}。可以縮短下面的「上傳資料保留」天數，或加大硬碟；空間回到警戒線以上時告警會自動結束。</p>`
      : thr != null ? `<p class="inline-note">剩下不到 ${fmtSize(thr)}（硬碟的 10% 與 20 GB 取較大者）時，會在「告警」通知平台管理員。</p>` : '';
    disk = `<div class="card"><h2>硬碟空間</h2>
      <div class="big${dk.low ? ' crit' : ''}" style="margin-bottom:0${dk.low ? ';color:var(--crit-ink)' : ''}">${gbNum(dk.free_bytes)}<small style="font-size:14px;font-weight:500;color:var(--ink-2);margin-left:4px">GB 可用</small></div>
      <div class="disk-bar"><span style="width:${pct(upl)}%;background:var(--s-a)"></span><span style="width:${pct(other)}%;background:var(--axis)"></span></div>
      <div class="lg"><span class="k"><i style="background:var(--s-a)"></i>上傳的資料 ${fmtSize(upl)}</span><span class="k"><i style="background:var(--axis)"></i>系統和其他檔案 ${fmtSize(other)}</span><span class="k"><i style="background:var(--track);box-shadow:inset 0 0 0 1px var(--line-2)"></i>可用 ${fmtSize(dk.free_bytes)}（${Math.round(freePct * 100)}%）</span></div>
      ${status}
      <p class="inline-note">硬碟共 ${fmtSize(dk.total_bytes)}。空間不夠時，電腦的上傳會被伺服器拒絕，資料會先留在電腦上，等空間足夠再補傳。</p></div>`;
  }
  const rt = s.retention;
  let keep = '';
  if (rt) {
    const label = d => d === 0 ? '永久（不自動刪除）' : `${d} 天${d === rt.default_days ? '（預設）' : ''}`;
    const opts = (rt.options || []).map(d => `<option value="${d}"${d === rt.days ? ' selected' : ''}>${esc(label(d))}</option>`).join('');
    const last = rt.last_run;
    const lastTxt = !last ? '還沒有執行過' : last.packages > 0
      ? `${fullTime(last.at)}，刪除 ${nf(last.packages)} 包、${fmtSize(last.bytes)}${last.failed ? `（${nf(last.failed)} 包刪除失敗）` : ''}`
      : `${fullTime(last.at)}，沒有過期的資料${last.failed ? `（${nf(last.failed)} 包刪除失敗）` : ''}`;
    keep = `<div class="card"><h2>上傳資料保留</h2>
      <p class="muted" style="font-size:12.5px;margin:-4px 0 10px;line-height:1.6">電腦上傳到伺服器的資料要保留多久，按每包資料的<b>記錄日期</b>計算，全部公司都一樣。超過的資料每天 ${esc(rt.cleanup_time || '03:00')} 自動刪除（檔案和紀錄一起刪，無法復原），事件紀錄會留下一筆：刪了幾包、多少 GB、現在最早的資料是哪一天。只有平台管理員看得到這個設定。</p>
      <div class="dl-row"><select data-retention aria-label="上傳資料保留天數" style="width:auto">${opts}</select></div>
      <dl class="kv wide" style="margin-top:12px">
        <dt>保留範圍</dt><dd>${rt.keep_from ? `記錄日期 ${esc(rt.keep_from)} 以後` : '全部保留'}</dd>
        <dt>伺服器上的資料</dt><dd>${rt.stored ? `${nf(rt.stored.packages)} 包、${fmtSize(rt.stored.bytes)}` : '—'}${rt.earliest_date ? `，最早 ${esc(rt.earliest_date)}` : ''}</dd>
        <dt>下次清理</dt><dd>${rt.days === 0 ? '永久保留，不會自動刪除' : rt.next_run_at ? esc(fullTime(rt.next_run_at)) : '—'}</dd>
        <dt>上次清理</dt><dd>${esc(lastTxt)}</dd>
      </dl></div>`;
  }
  $('#page-server').innerHTML = `
    <div class="grid2">
      <div class="card"><h2>連線資訊</h2>
        <dl class="kv wide">
          <dt>伺服器版本</dt><dd>${esc(s.version ? 'v' + s.version : '—')}</dd>
          <dt>後台網址</dt><dd>${s.admin_url ? copyRow(s.admin_url) : '—'}</dd>
          <dt>公開位址</dt><dd class="mono">${esc(s.public_ip || '—')}${s.public_port ? ':' + esc(s.public_port) : ''}</dd>
          <dt>連線碼開頭</dt><dd class="mono">${esc(s.connection_prefix || '—')}</dd>
          <dt>已連線電腦</dt><dd>${s.devices_total == null ? '—' : nf(s.devices_total) + ' 台'}</dd>
          <dt>這次啟動</dt><dd>${s.started_at ? `${fullTime(s.started_at)}（已執行 ${dur(now - s.started_at)}）` : '—'}</dd>
        </dl>
        <p class="inline-note">員工電腦用的連線碼長這樣：<span class="mono">${esc(s.connection_prefix || 'fde://…')}/k/金鑰?fp=指紋</span>。連線碼在「帳號與金鑰」新增使用者時產生。</p>
      </div>
      <div class="card"><h2>憑證指紋</h2>
        <p class="muted" style="font-size:12.5px;margin:-4px 0 6px;line-height:1.6">連線碼最後的 <span class="mono">fp=</span> 就是這一串。FDE Recorder 只連指紋相符的伺服器；有人冒充這台伺服器時指紋會不同，軟體會拒絕連線。</p>
        <div class="fp"><kbd>${esc(s.fingerprint_b32 || '—')}</kbd>${s.fingerprint_b32 ? `<button class="btn sm" data-act="copy" data-v="${esc(s.fingerprint_b32)}">複製</button>` : ''}</div>
        <h3 style="margin-top:14px">完整 SHA-256</h3>
        <div class="fp"><span class="mono" style="flex:1;min-width:0">${esc(s.fingerprint_hex || '—')}</span>${s.fingerprint_hex ? `<button class="btn sm" data-act="copy" data-v="${esc(s.fingerprint_hex)}">複製</button>` : ''}</div>
        <dl class="kv wide" style="margin-top:12px"><dt>憑證到期</dt><dd>${s.cert_not_after ? esc(dateOnly(s.cert_not_after) + left) : '—'}</dd></dl>
        <p class="inline-note">瀏覽器打開後台時會說連線「不安全」，是因為憑證是伺服器自己產生的、不是外部機構簽發的。可以在網址列的憑證資訊裡，核對 SHA-256 指紋是否跟上面一樣。</p>
      </div>
    </div>
    ${disk || keep ? `<div class="grid2" style="margin-top:14px">${disk}${keep}</div>` : ''}`;
}
async function saveRetention(days) {
  try {
    const r = await api('/server/retention', { method: 'PUT', body: { days } });
    if (S.server) S.server.retention = r;
    toast(days === 0 ? '已改成永久保留' : `已改成保留 ${days} 天`);
  } catch (e) { if (!isRedirectErr(e)) toastErr(e); }
  if (S.page === 'server') drawServer();
}
CHANGE.push(el => {
  if (!el.matches('[data-retention]')) return false;
  const rt = S.server && S.server.retention, days = Number(el.value);
  if (!rt) return true;
  const imp = (rt.impact || []).find(x => x.days === days);
  drawServer();   // the select shows the saved value until the change is confirmed
  if (days !== 0 && imp && imp.packages > 0) {
    confirmBox('縮短上傳資料保留天數',
      `改成 ${days} 天後，記錄日期在 ${esc(imp.keep_from)} 之前的 <b>${nf(imp.packages)} 包、${esc(fmtSize(imp.bytes))}</b> 會在下一次自動清理（${esc(fullTime(rt.next_run_at))}）時刪除，刪除後無法復原。`,
      `改成 ${days} 天`, () => saveRetention(days));
  } else saveRetention(days);
  return true;
});
