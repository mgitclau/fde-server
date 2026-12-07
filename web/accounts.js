'use strict';
/* 帳號與金鑰 #accounts[/<company_id>] — company accounts (platform), users & keys, one-time setup links / connection codes. */

const acc = { list: null, keys: {} };
RESETS.push(() => { acc.list = null; acc.keys = {}; });
const coById = id => acc.list && acc.list.find(c => c.id === id);

PAGES.accounts = async (arg, live) => {
  const sec = $('#page-accounts');
  const coId = S.isPlat ? (arg ? parseInt(arg, 10) : null) : S.me.user.company_id;
  if (coId) return companyPage(coId, live);
  if (acc.list) drawCompanyList(); else sec.innerHTML = loadingHtml();
  const list = await api('/companies');
  if (!live()) return;
  acc.list = list || []; mergeCompanies(acc.list);
  drawCompanyList();
};
async function companyPage(id, live) {
  const sec = $('#page-accounts');
  if (coById(id) && acc.keys[id]) drawCompany(id); else sec.innerHTML = loadingHtml();
  let list, keys;
  try {
    [list, keys] = await Promise.all([api('/companies'), api(`/companies/${id}/keys`), S.server ? null : api('/server').then(s => { S.server = s; }).catch(() => null)]);
  } catch (e) {
    if (e.status !== 404) throw e;
    if (live()) sec.innerHTML = `${S.isPlat ? '<a class="back" href="#accounts">← 全部公司帳號</a>' : ''}<div class="card"><h2>找不到這家公司</h2></div>`;
    return;
  }
  if (!live()) return;
  acc.list = list || []; acc.keys[id] = keys || []; mergeCompanies(acc.list);
  if (!coById(id)) { sec.innerHTML = '<div class="card"><h2>找不到這家公司</h2></div>'; return; }
  drawCompany(id);
  if (S.pendingNewKey === id) { S.pendingNewKey = null; openNewKey(id); }
}
async function reloadCompany(id) {
  const [list, keys] = await Promise.all([api('/companies'), id ? api(`/companies/${id}/keys`) : null]);
  acc.list = list || []; if (id) acc.keys[id] = keys || [];
  mergeCompanies(acc.list);
  S.ovAt = 0;   // device states may have changed
  if (S.page === 'accounts') { if (id && (S.isPlat ? parseInt(S.arg, 10) === id : true)) drawCompany(id); else if (!S.arg) drawCompanyList(); }
}

/* ---------- company list (platform) ---------- */
function adminCell(c) {
  const ads = c.admins || [];
  if (!ads.length) return '<span class="muted">—</span>';
  const a = ads[0];
  const pend = ads.some(x => x.pending_setup) ? ' <span class="pill warn sm nodot">還沒設定密碼</span>' : '';
  return `<b>${esc(a.display_name || a.username)}${ads.length > 1 ? ` 等 ${ads.length} 人` : ''}</b><small>${esc(c.contact_email || '帳號 ' + a.username)}${pend}</small>`;
}
function drawCompanyList() {
  const list = acc.list || [];
  $('#pageSub').textContent = TITLES.accounts[1];
  const rows = list.map(c => {
    const n = c.key_counts || {};
    return `<tr class="click" data-act="open-co" data-v="${c.id}" tabindex="0">
      <td class="who"><b>${esc(c.short || c.name)}</b><small>建立於 ${dateOnly(c.created_at)} · 電腦編號 ${esc(c.prefix || '')}-01 起</small></td>
      <td class="who">${adminCell(c)}</td>
      <td class="nowrap">使用中 ${n.bound || 0} · 未使用 ${n.unused || 0} · 已停用 ${n.revoked || 0}</td>
      <td class="n">${c.devices_online || 0} / ${c.devices_total || 0} 台</td>
      <td>${c.active ? '<span class="pill good">啟用中</span>' : '<span class="pill idle">已停用</span>'}</td>
      <td class="n"><span class="linkbtn">管理 →</span></td></tr>`;
  }).join('');
  $('#page-accounts').innerHTML = `<div class="note"><span>💡</span><span><b>每家公司一個帳號。</b>公司管理員登入後只看得到自己公司的電腦、告警、上傳量和事件，也能自己新增使用者、發金鑰。</span></div>
    <div class="toolbar"><h2 style="margin:0">公司帳號</h2><span class="grow"></span><button class="btn primary" data-act="new-co">＋ 新增公司帳號</button></div>
    <div class="card flush"><div class="tbl-wrap"><table class="tbl" style="min-width:780px"><thead><tr><th>公司</th><th>管理員</th><th>金鑰</th><th class="n">電腦在線</th><th>帳號狀態</th><th></th></tr></thead><tbody>${rows || '<tr><td colspan="6" class="empty">還沒有公司帳號。按右上角「新增公司帳號」建立第一家，建立後會產生一個設定密碼的連結，交給那家公司的管理員。</td></tr>'}</tbody></table></div></div>`;
}
ACT['open-co'] = (t, v) => { location.hash = 'accounts/' + v; };

/* ---------- one company: users & keys ---------- */
function keyRow(k) {
  const d = k.device;
  const stp = k.status === 'bound' ? '<span class="pill good">使用中</span>' : k.status === 'unused' ? '<span class="pill info">未使用</span>' : '<span class="pill idle">已停用</span>';
  let pc;
  if (d && k.status === 'bound') pc = `<a href="#device/${d.id}"><b>${esc(d.label)}</b></a><small>${osLong(d)} · ${esc(d.hostname || '—')}</small>`;
  else if (d && k.status === 'revoked') pc = `<span class="muted">${esc(d.label)} · ${esc(d.hostname || '')}</span><small>停用中，重新啟用後恢復</small>`;
  else pc = `<span class="muted">—</span>${k.note ? `<small>${esc(k.note)}</small>` : ''}`;
  const pcState = d && k.status === 'bound' ? `${statePill(d)}<span class="cell-sub">${esc(stateSub(d))}</span>` : '<span class="muted">—</span>';
  let ops = '';
  if (k.status === 'bound') ops = `<button class="btn sm" data-act="key-unbind" data-v="${k.id}">解綁電腦</button><button class="btn sm" data-act="key-revoke" data-v="${k.id}">停用</button>`;
  if (k.status === 'unused') ops = `<button class="btn sm" data-act="key-regen" data-v="${k.id}">重新產生連線碼</button><button class="btn sm" data-act="key-revoke" data-v="${k.id}">停用</button>`;
  if (k.status === 'revoked') ops = `<button class="btn sm" data-act="key-enable" data-v="${k.id}">重新啟用</button>`;
  ops += `<button class="btn sm" data-act="key-edit" data-v="${k.id}">編輯</button>`;
  const sub = [k.dept || '—', k.status === 'bound' && k.note ? k.note : ''].filter(Boolean).join(' · ');
  return `<tr><td class="who"><b>${esc(k.user_name)}</b><small>${esc(sub)}</small></td>
    <td class="nowrap"><code class="key">fde_••••${esc(k.tail)}</code><span class="cell-sub">建立於 ${k.created_at ? md(k.created_at) : '—'}${k.created_by ? ' · ' + esc(k.created_by) : ''}</span></td>
    <td>${stp}</td><td class="who">${pc}</td><td>${pcState}</td><td><div class="ops">${ops}</div></td></tr>`;
}
function drawCompany(id) {
  const c = coById(id); if (!c) return;
  const keys = acc.keys[id] || [];
  const n = s => keys.filter(k => k.status === s).length;
  const order = { bound: 0, unused: 1, revoked: 2 };
  const ks = keys.slice().sort((a, b) => (order[a.status] ?? 3) - (order[b.status] ?? 3) || String(a.device ? a.device.label : '').localeCompare(String(b.device ? b.device.label : ''), 'en', { numeric: true }) || a.id - b.id);
  const ex = ks.find(k => k.status === 'bound' && k.device);
  const exUser = ex ? ex.user_name : '陳小明', exHost = ex ? ex.device.hostname || '—' : 'DESKTOP-0000', exTail = ex ? ex.tail : 'XXXX';
  const prefix = (S.server && S.server.connection_prefix) || 'fde://' + location.host;
  const off = typeof c.utc_offset_min === 'number' ? c.utc_offset_min : S.tz;
  const admins = (c.admins || []).map(a => {
    const lt = !a.active ? ['idle', '–'] : a.pending_setup ? ['warn', '!'] : ['good', '✓'];
    const state = !a.active ? ' · 已停用' : a.pending_setup ? ' · 還沒設定密碼' : '';
    return `<div class="perm"><span class="lt ${lt[0]}">${lt[1]}</span><b>${esc(a.display_name || a.username)}</b><span class="muted">${esc(a.username)} · 公司管理員${state}</span>${S.isPlat ? `<button class="btn sm" data-act="admin-reset" data-v="${a.id}">${a.pending_setup ? '重新產生設定連結' : '重設密碼'}</button>` : ''}</div>`;
  }).join('');
  $('#pageSub').textContent = `${c.short || c.name} 的使用者和金鑰`;
  $('#page-accounts').innerHTML = `${S.isPlat ? '<a class="back" href="#accounts">← 全部公司帳號</a>' : ''}
    <div class="card dhead">
      <div><div class="dname">${esc(c.short || c.name)}</div>
        <div class="dmeta"><span>${esc(REGION[c.region] || c.region || '')} · ${tzName(off)}</span><span>電腦編號 ${esc(c.prefix || '')}-01 起</span><span>建立於 ${dateOnly(c.created_at)}</span>${c.contact_name || c.contact_email ? `<span>聯絡人 ${esc([c.contact_name, c.contact_email].filter(Boolean).join(' · '))}</span>` : ''}</div></div>
      <div class="dh-r">${c.active ? '<span class="pill good">帳號啟用中</span>' : '<span class="pill idle">帳號已停用</span>'}${S.isPlat ? `<button class="btn sm" data-act="co-toggle" data-v="${c.id}">${c.active ? '停用這個帳號' : '重新啟用帳號'}</button>` : ''}</div>
    </div>
    <div class="kpis" style="margin-top:14px">
      <div class="kpi"><div class="l">金鑰</div><div class="v">${keys.length}<small>把</small></div><div class="s">一台電腦一把</div></div>
      <div class="kpi"><div class="l">使用中</div><div class="v">${n('bound')}<small>把</small></div><div class="s">已綁定電腦</div></div>
      <div class="kpi"><div class="l">未使用</div><div class="v">${n('unused')}<small>把</small></div><div class="s">發了，還沒裝</div></div>
      <div class="kpi"><div class="l">已停用</div><div class="v">${n('revoked')}<small>把</small></div><div class="s">離職或遺失</div></div>
    </div>
    <div class="note"><span>🔑</span><span><b>一台電腦一把金鑰。</b>金鑰第一次連上就跟那台電腦綁定，複製到別台會被拒絕，資料不會混在一起。員工離職 → 按「停用」；換電腦 → 按「解綁電腦」，再把同一把金鑰裝到新電腦。同一人有兩台電腦，就發兩把。</span></div>
    <div class="card flush">
      <div style="padding:16px 18px 10px;display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap"><h2 style="margin:0">使用者與金鑰</h2><button class="btn primary" data-act="new-key" data-v="${c.id}"${c.active ? '' : ' disabled title="帳號停用中，不能新增使用者"'}>＋ 新增使用者</button></div>
      <div class="tbl-wrap"><table class="tbl" style="min-width:980px"><thead><tr><th>使用者</th><th>金鑰</th><th>金鑰狀態</th><th>綁定的電腦</th><th>電腦狀態</th><th>操作</th></tr></thead><tbody>${ks.map(keyRow).join('') || '<tr><td colspan="6" class="empty">還沒有使用者，按右上角「新增使用者」</td></tr>'}</tbody></table></div>
    </div>
    <div class="grid2" style="margin-top:14px">
      <div class="card"><h2>員工電腦上的軟體長這樣</h2>
        <div class="appwin">
          <div class="appbar"><span class="dots"><i></i><i></i><i></i></span>FDE Recorder — 設定</div>
          <div class="appbody">
            <div class="apptabs"><span>功能開關</span><span>功能檢查</span><span>權限檢查</span><span class="on">伺服器</span></div>
            <div class="muted" style="font-size:12px">連線碼</div>
            <div class="appinput">${esc(prefix)}/k/••••-••••-••••-${esc(exTail)}?fp=••••</div>
            <div class="appok"><span class="lt good" style="width:18px;height:18px;font-size:10px">✓</span><span>已連線：${esc(c.short || c.name)} · ${esc(exUser)}<br><span class="muted" style="font-weight:400">這把金鑰已綁定這台電腦（${esc(exHost)}）</span></span></div>
            <p class="muted" style="font-size:12px;margin:10px 0 0">連線後自動下載公司的設定、開始錄製。修改或中斷連線要輸入軟體密碼，員工不能自己斷開。</p>
          </div>
        </div>
      </div>
      <div class="card"><h2>可以登入這個後台的人</h2>
        ${admins || '<p class="muted" style="margin:0 0 8px">還沒有公司管理員。</p>'}
        <div class="perm"><span class="lt idle">–</span><b>平台管理員</b><span class="muted">看得到所有公司</span></div>
        ${S.isPlat ? `<button class="btn sm" data-act="new-admin" data-v="${c.id}" style="margin-top:10px">＋ 新增另一位管理員</button>` : ''}
        <p class="muted" style="font-size:12.5px;margin:12px 0 0;line-height:1.7">公司管理員可以：看自己公司的電腦、告警、上傳量和事件；新增、停用、解綁金鑰；改自己公司和每台電腦的遠端設定。<br>不能：看別家公司、改平台預設值。</p>
      </div>
    </div>`;
}

/* ---------- modals ---------- */
const dlgErr = msg => { const el = $('#dlgErr'); if (!el) return toast(msg); el.textContent = msg; el.hidden = !msg; };
function showCode(k, code, coId) {
  const host = (/^fde:\/\/([^/]+)/.exec(code || '') || [])[1] || '';
  modal(`<h2>${esc(k.user_name)} 的連線碼</h2>
    <p class="warn-box">只會顯示這一次。關掉之後就看不到完整內容；遺失了就按「重新產生連線碼」，舊的會立刻失效。</p>
    ${codeBox(code)}
    <p class="muted" style="font-size:12.5px;margin:4px 0 14px">前半段是伺服器位址（${esc(host)}），後半段是金鑰和伺服器的憑證指紋。整串交給 ${esc(k.user_name)} 就好。</p>
    <h3>員工要做的事</h3>
    <ol><li>安裝 FDE Recorder。</li><li>打開「設定 → 伺服器」，貼上連線碼，按「連線」。</li><li>看到「已連線：${esc(coShort(coId))} · ${esc(k.user_name)}」就完成。金鑰會跟這台電腦綁定，電腦出現在「裝置總覽」。</li></ol>
    <div class="mfoot"><button class="btn primary" data-act="close-modal">我已經複製好了</button></div>`, { sticky: true, focus: '[data-act=copy]' });
}
function showSetupLink(title, name, username, link) {
  modal(`<h2>${esc(title)}</h2>
    <p class="warn-box">只會顯示這一次。關掉之後就看不到這個連結；遺失了可以在公司頁面按「重新產生設定連結」，舊的會立刻失效。</p>
    ${codeBox(link)}
    <p class="muted" style="font-size:12.5px;margin:4px 0 14px">這是 ${esc(name)} 設定密碼用的連結，7 天內有效、只能用一次。</p>
    <h3>接下來</h3>
    <ol><li>用你們平常的聯絡方式，把連結傳給 ${esc(name)}。</li><li>${esc(name)} 打開連結、設定自己的密碼，之後用帳號「${esc(username)}」登入。第一次打開時瀏覽器會提醒連線「不安全」，因為伺服器的憑證是自己產生的，按「進階 → 繼續前往」即可。</li><li>登入後就能自己新增使用者、產生連線碼。</li></ol>
    <div class="mfoot"><button class="btn primary" data-act="close-modal">我已經複製好了</button></div>`, { sticky: true, focus: '[data-act=copy]' });
}
function openNewKey(coId) {
  modal(`<h2>新增使用者 · ${esc(coShort(coId))}</h2>
    <p class="muted" style="font-size:13px;margin:0 0 14px">一台電腦一把金鑰。同一個人有兩台電腦，就新增兩次。</p>
    <div class="errbox" id="dlgErr" hidden></div>
    <form id="fNewKey" data-co="${coId}" class="form" novalidate>
      <label>姓名<input name="user" required maxlength="40" placeholder="例如：陳小明" autocomplete="off"></label>
      <label>部門 <span class="opt">（可不填）</span><input name="dept" maxlength="40" placeholder="例如：業務" autocomplete="off"></label>
      <div class="mfoot"><button type="button" class="btn" data-act="close-modal">取消</button><button class="btn primary" type="submit">產生金鑰</button></div>
    </form>`);
}
function openNewCo() {
  modal(`<h2>新增公司帳號</h2>
    <div class="errbox" id="dlgErr" hidden></div>
    <form id="fNewCo" class="form" novalidate>
      <label>公司名稱<input name="name" required maxlength="40" placeholder="例如：C 商事" autocomplete="off"></label>
      <label>國家／地區<select name="region"><option value="TW">台灣（台北時間）</option><option value="JP">日本（日本時間）</option></select><span class="hint">決定這家公司的當地時間：上傳時段、「當地 12:00」都用這個時區算。</span></label>
      <label>管理員姓名<input name="admin_name" required maxlength="40" placeholder="例如：林經理" autocomplete="off"></label>
      <label>管理員登入帳號<input name="admin_username" required maxlength="32" placeholder="例如：lin" autocomplete="off" autocapitalize="off" spellcheck="false"><span class="hint">英文字母、數字或 . _ -，之後用來登入後台。</span></label>
      <label>聯絡 Email <span class="opt">（可不填）</span><input name="email" type="email" maxlength="120" placeholder="name@company.example" autocomplete="off"></label>
      <p class="muted" style="font-size:12.5px;margin:0">建立後會產生一個設定密碼的連結（只顯示一次），由你交給這位管理員。</p>
      <div class="mfoot"><button type="button" class="btn" data-act="close-modal">取消</button><button class="btn primary" type="submit">建立帳號</button></div>
    </form>`);
}
function openNewAdmin(coId) {
  modal(`<h2>新增管理員 · ${esc(coShort(coId))}</h2>
    <div class="errbox" id="dlgErr" hidden></div>
    <form id="fNewAdmin" data-co="${coId}" class="form" novalidate>
      <label>姓名<input name="name" required maxlength="40" placeholder="例如：林經理" autocomplete="off"></label>
      <label>登入帳號<input name="username" required maxlength="32" placeholder="例如：lin" autocomplete="off" autocapitalize="off" spellcheck="false"><span class="hint">英文字母、數字或 . _ -</span></label>
      <div class="mfoot"><button type="button" class="btn" data-act="close-modal">取消</button><button class="btn primary" type="submit">建立並產生連結</button></div>
    </form>`);
}
function openEditKey(k) {
  modal(`<h2>編輯使用者</h2>
    <div class="errbox" id="dlgErr" hidden></div>
    <form id="fEditKey" data-key="${k.id}" data-co="${k.company_id}" class="form" novalidate>
      <label>姓名<input name="user" required maxlength="40" value="${esc(k.user_name)}" autocomplete="off"></label>
      <label>部門<input name="dept" maxlength="40" value="${esc(k.dept || '')}" autocomplete="off"></label>
      <label>備註 <span class="opt">（只有後台看得到）</span><input name="note" maxlength="120" value="${esc(k.note || '')}" placeholder="例如：已發給員工，還沒安裝" autocomplete="off"></label>
      <div class="mfoot"><button type="button" class="btn" data-act="close-modal">取消</button><button class="btn primary" type="submit">儲存</button></div>
    </form>`);
}
const USER_RE = /^[A-Za-z0-9._-]{2,32}$/;
SUBMIT.fNewKey = async (f, fd) => {
  const user = String(fd.get('user') || '').trim(), dept = String(fd.get('dept') || '').trim(), co = parseInt(f.dataset.co, 10);
  if (!user) return dlgErr('請輸入姓名。');
  await busy($('button[type=submit]', f), async () => {
    try {
      const r = await api(`/companies/${co}/keys`, { method: 'POST', body: dept ? { user_name: user, dept } : { user_name: user } });
      showCode(r.key, r.connection_code, co);
      reloadCompany(co).catch(() => null);
    } catch (e) { if (!isRedirectErr(e)) dlgErr(e.message); }
  });
};
SUBMIT.fNewCo = async (f, fd) => {
  const name = String(fd.get('name') || '').trim(), region = String(fd.get('region') || 'TW');
  const adminName = String(fd.get('admin_name') || '').trim(), username = String(fd.get('admin_username') || '').trim(), email = String(fd.get('email') || '').trim();
  if (!name) return dlgErr('請輸入公司名稱。');
  if (!adminName) return dlgErr('請輸入管理員姓名。');
  if (!USER_RE.test(username)) return dlgErr('登入帳號請用 2–32 個英文字母、數字或 . _ -。');
  if (email && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(email)) return dlgErr('Email 格式不對。');
  const body = { name, region, admin_username: username, admin_display_name: adminName, contact_name: adminName };
  if (email) body.contact_email = email;
  await busy($('button[type=submit]', f), async () => {
    try {
      const r = await api('/companies', { method: 'POST', body });
      acc.list = null; S.ovAt = 0;
      const short = (r.company && r.company.short) || name;
      if (r.company && r.company.id) { mergeCompanies([r.company]); location.hash = 'accounts/' + r.company.id; }
      showSetupLink(`已建立「${short}」`, adminName, (r.admin && r.admin.username) || username, r.setup_link);
      ensureOverview(0).catch(() => null);
    } catch (e) { if (!isRedirectErr(e)) dlgErr(e.code === 'conflict' || e.status === 409 ? (e.message || '這個登入帳號已經有人用了，請換一個。') : e.message); }
  });
};
SUBMIT.fNewAdmin = async (f, fd) => {
  const name = String(fd.get('name') || '').trim(), username = String(fd.get('username') || '').trim(), co = parseInt(f.dataset.co, 10);
  if (!name) return dlgErr('請輸入姓名。');
  if (!USER_RE.test(username)) return dlgErr('登入帳號請用 2–32 個英文字母、數字或 . _ -。');
  await busy($('button[type=submit]', f), async () => {
    try {
      const r = await api(`/companies/${co}/admins`, { method: 'POST', body: { username, display_name: name } });
      showSetupLink(`已新增管理員 ${name}`, name, (r.admin && r.admin.username) || username, r.setup_link);
      reloadCompany(co).catch(() => null);
    } catch (e) { if (!isRedirectErr(e)) dlgErr(e.message); }
  });
};
SUBMIT.fEditKey = async (f, fd) => {
  const user = String(fd.get('user') || '').trim(), co = parseInt(f.dataset.co, 10);
  if (!user) return dlgErr('請輸入姓名。');
  await busy($('button[type=submit]', f), async () => {
    try {
      await api(`/keys/${f.dataset.key}`, { method: 'PATCH', body: { user_name: user, dept: String(fd.get('dept') || '').trim(), note: String(fd.get('note') || '').trim() } });
      closeModal(); toast('已儲存');
      reloadCompany(co).catch(() => null);
    } catch (e) { if (!isRedirectErr(e)) dlgErr(e.message); }
  });
};

/* ---------- actions ---------- */
const curCo = () => S.isPlat ? parseInt(S.arg, 10) : S.me.user.company_id;
const keyById = id => (acc.keys[curCo()] || []).find(k => String(k.id) === String(id));
ACT['new-co'] = () => openNewCo();
ACT['new-key'] = (t, v) => openNewKey(parseInt(v, 10));
ACT['new-admin'] = (t, v) => openNewAdmin(parseInt(v, 10));
ACT['key-edit'] = (t, v) => { const k = keyById(v); if (k) openEditKey(k); };
ACT['co-toggle'] = (t, v) => {
  const c = coById(parseInt(v, 10)); if (!c) return;
  const doIt = async () => {
    await api(`/companies/${c.id}`, { method: 'PATCH', body: { active: !c.active } });
    toast(c.active ? '帳號已停用：公司管理員無法登入，電腦停止記錄和上傳。' : '帳號已重新啟用');
    await reloadCompany(c.id);
  };
  const names = (c.admins || []).map(a => a.display_name || a.username).join('、') || '公司管理員';
  if (c.active) confirmBox('停用公司帳號', `停用後，${esc(names)} 無法登入後台，${esc(c.short)} 的電腦會停止記錄和上傳。資料保留，之後可以重新啟用。`, '停用', doIt);
  else confirmBox('重新啟用公司帳號', `${esc(c.short)} 的管理員可以再登入，電腦在下一次心跳恢復記錄和上傳。`, '重新啟用', doIt, { danger: false });
};
ACT['admin-reset'] = (t, v) => {
  const c = coById(curCo()); const a = c && (c.admins || []).find(x => String(x.id) === String(v)); if (!a) return;
  const name = a.display_name || a.username;
  confirmBox(a.pending_setup ? '重新產生設定連結' : `重設 ${esc(name)} 的密碼`,
    `${a.pending_setup ? '舊的設定連結會立刻失效。' : `${esc(name)} 原本的密碼和登入狀態會立刻失效。`}接著會產生一個新的設定密碼連結（只顯示一次），請把它傳給 ${esc(name)}。`,
    a.pending_setup ? '產生新連結' : '重設密碼', async () => {
      const r = await api(`/admins/${a.id}/reset`, { method: 'POST' });
      showSetupLink(`${name} 的設定密碼連結`, name, a.username, r.setup_link);
      reloadCompany(c.id).catch(() => null);
    });
};
ACT['key-unbind'] = (t, v) => {
  const k = keyById(v); if (!k) return;
  const d = k.device || {};
  confirmBox('解綁電腦', `解綁後，${esc(d.label || '這台電腦')}（${esc(d.hostname || '—')}）會在下一次心跳停止記錄和上傳，已上傳的資料保留。<br>這把金鑰（••••${esc(k.tail)}）可以裝到 ${esc(k.user_name)} 的新電腦上，用原本的連線碼就行。`, '解綁', async () => {
    await api(`/keys/${k.id}/unbind`, { method: 'POST' });
    toast('已解綁。原本的連線碼可以裝到新電腦。');
    await reloadCompany(k.company_id);
  });
};
ACT['key-revoke'] = (t, v) => {
  const k = keyById(v); if (!k) return;
  const d = k.status === 'bound' && k.device;
  confirmBox('停用金鑰', `${esc(k.user_name)} 的金鑰（••••${esc(k.tail)}）停用後${d ? `，${esc(d.label)} 會在下一次心跳停止記錄和上傳` : '就不能再用來連線'}。已上傳的資料保留，之後可以重新啟用。`, '停用', async () => {
    await api(`/keys/${k.id}/revoke`, { method: 'POST' });
    toast('金鑰已停用');
    await reloadCompany(k.company_id);
  });
};
ACT['key-enable'] = (t, v) => {
  const k = keyById(v); if (!k) return;
  const d = k.device;
  confirmBox('重新啟用金鑰', `${esc(k.user_name)} 的金鑰（••••${esc(k.tail)}）會恢復可用${d ? `，${esc(d.label)} 會在下一次心跳恢復記錄和上傳` : '，可以再用來連線'}。`, '重新啟用', async () => {
    await api(`/keys/${k.id}/enable`, { method: 'POST' });
    toast('金鑰已重新啟用');
    await reloadCompany(k.company_id);
  }, { danger: false });
};
ACT['key-regen'] = (t, v) => {
  const k = keyById(v); if (!k) return;
  confirmBox('重新產生連線碼', `${esc(k.user_name)} 原本的連線碼（••••${esc(k.tail)}）會立刻失效。新的連線碼只會顯示一次。`, '重新產生', async () => {
    const r = await api(`/keys/${k.id}/regenerate`, { method: 'POST' });
    showCode(r.key || k, r.connection_code, k.company_id);
    reloadCompany(k.company_id).catch(() => null);
  });
};
