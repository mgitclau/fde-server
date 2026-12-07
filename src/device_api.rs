//! Device API used by FDE Recorder (API.md §3).
use crate::db::add_event;
use crate::logic::{self, Dev, HbIn, Snap};
use crate::server::{St, J};
use crate::util::*;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::StatusCode;
use axum::Json;
use futures_util::StreamExt;
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::net::SocketAddr;
use std::path::{Path as FsPath, PathBuf};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};

pub const MAX_CHUNK: u64 = 8 * 1024 * 1024;
pub const MAX_PACKAGE: i64 = 4 * 1024 * 1024 * 1024;
const MAX_JSON: usize = 256 * 1024;

fn unauthorized(code: &'static str, msg: &str) -> ApiError {
    ApiError::new(StatusCode::UNAUTHORIZED, code, msg)
}

/// Authenticated device (Bearer device_token).
pub struct DeviceAuth(pub Dev);

impl FromRequestParts<St> for DeviceAuth {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &St) -> Result<Self, Self::Rejection> {
        let token = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .map(|s| s.trim().to_string())
            .ok_or_else(|| unauthorized("invalid_token", "缺少 device_token"))?;
        let th = sha256_hex(token.as_bytes());
        let conn = st.db.lock();
        let id: Option<i64> = conn.query_row("SELECT id FROM devices WHERE token_hash=?1", [&th], |r| r.get(0)).optional()?;
        let id = id.ok_or_else(|| unauthorized("invalid_token", "device_token 無效，請重新連線"))?;
        let dev = logic::load_device(&conn, id)?.ok_or_else(|| unauthorized("invalid_token", "device_token 無效"))?;
        if dev.detached_at.is_some() || (dev.key_device_id != Some(dev.id) && dev.key_status != "revoked") {
            return Err(unauthorized("unbound", "這台電腦已解綁"));
        }
        if dev.key_status == "revoked" {
            return Err(unauthorized("key_revoked", "金鑰已停用"));
        }
        let active: i64 = conn.query_row("SELECT active FROM companies WHERE id=?1", [dev.company_id], |r| r.get(0))?;
        if active == 0 {
            return Err(unauthorized("company_disabled", "公司帳號已停用"));
        }
        Ok(DeviceAuth(dev))
    }
}

fn config_payload(snap: &Snap, dev_company: i64, dev_id: i64) -> (i64, Value, i64) {
    let s = snap.eff_settings(dev_company, dev_id);
    let hb_sec = settings_hb_sec(&s);
    (snap.config_version(dev_company, dev_id), Value::Object(s), hb_sec)
}

fn settings_hb_sec(s: &Map<String, Value>) -> i64 {
    crate::settings::get_i64(s, "hb", 1).max(1) * 60
}

// ------------------------------------------------------------------ enroll

#[derive(Deserialize)]
pub struct EnrollIn {
    key: String,
    machine_id_hash: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    os_family: String,
    #[serde(default)]
    app_version: String,
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().filter(|c| !c.is_control()).take(n).collect()
}

pub async fn enroll(State(st): State<St>, ConnectInfo(addr): ConnectInfo<SocketAddr>, J(b): J<EnrollIn>) -> ApiResult<Json<Value>> {
    let ip = ip_key(addr.ip());
    st.limiter.check(&format!("enrollfail:{ip}"), 30, 3600)?;
    st.limiter.hit(&format!("enroll:{ip}"), 10, 60)?;
    let fail = |e: ApiError| {
        st.limiter.record(&format!("enrollfail:{ip}"));
        e
    };
    let mh = b.machine_id_hash.trim().to_lowercase();
    if mh.len() < 16 || mh.len() > 128 || !mh.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::bad("machine_id_hash 格式不正確"));
    }
    let os_family = match b.os_family.trim() {
        "windows" | "macos" => b.os_family.trim().to_string(),
        "" => String::new(),
        _ => return Err(ApiError::bad("os_family 必須是 windows 或 macos")),
    };
    let (hostname, os, app_version) = (clip(&b.hostname, 128), clip(&b.os, 128), clean_version(&b.app_version));
    let not_found = || ApiError::new(StatusCode::NOT_FOUND, "key_not_found", "找不到這把金鑰，請確認連線碼");
    let key = normalize_key(&b.key).ok_or_else(|| fail(not_found()))?;
    let kh = key_hash(&key);
    let conn = st.db.lock();
    let row: Option<(i64, i64, String, Option<i64>, String, String, String)> = conn
        .query_row(
            "SELECT id,company_id,status,device_id,user_name,dept,tail FROM access_keys WHERE key_hash=?1",
            [&kh],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?;
    let (key_id, company_id, status, bound_dev, user_name, dept, tail) = row.ok_or_else(|| fail(not_found()))?;
    if status == "revoked" {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "key_revoked", "這把金鑰已停用"));
    }
    let companies = logic::load_companies(&conn)?;
    let company = companies.get(&company_id).ok_or_else(ApiError::not_found)?;
    if !company.active {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "company_disabled", "公司帳號已停用"));
    }
    let t = now();
    let token = format!("fdt_{}", random_token(32));
    let th = sha256_hex(token.as_bytes());
    let device_id: i64;
    let label: String;
    if status == "bound" {
        let did = bound_dev.ok_or_else(|| ApiError::internal("bound key without device"))?;
        let (dmh, dlabel): (String, String) = conn.query_row("SELECT machine_hash,label FROM devices WHERE id=?1", [did], |r| Ok((r.get(0)?, r.get(1)?)))?;
        if dmh != mh {
            return Err(fail(ApiError::conflict("key_bound_elsewhere", "這把金鑰已經綁定另一台電腦")));
        }
        conn.execute(
            "UPDATE devices SET token_hash=?1, hostname=CASE WHEN ?2='' THEN hostname ELSE ?2 END, os=CASE WHEN ?3='' THEN os ELSE ?3 END,
             os_family=CASE WHEN ?4='' THEN os_family ELSE ?4 END, app_version=CASE WHEN ?5='' THEN app_version ELSE ?5 END WHERE id=?6",
            params![th, hostname, os, os_family, app_version, did],
        )?;
        add_event(&conn, t, "key", "重新連線", &format!("{user_name} 的金鑰 ••••{tail} 在同一台電腦重新連線（{dlabel}）"), Some(did), Some(company_id), None)?;
        device_id = did;
        label = dlabel;
    } else {
        let no: i64 = conn.query_row("SELECT next_device_no FROM companies WHERE id=?1", [company_id], |r| r.get(0))?;
        conn.execute("UPDATE companies SET next_device_no=next_device_no+1 WHERE id=?1", [company_id])?;
        label = format!("{}-{:02}", company.prefix, no);
        conn.execute(
            "INSERT INTO devices(company_id,key_id,label,machine_hash,token_hash,hostname,os,os_family,app_version,enrolled_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
            params![company_id, key_id, label, mh, th, hostname, os, os_family, app_version, t],
        )?;
        device_id = conn.last_insert_rowid();
        conn.execute("UPDATE access_keys SET status='bound', device_id=?1 WHERE id=?2", params![device_id, key_id])?;
        let host = if hostname.is_empty() { "電腦".to_string() } else { hostname.clone() };
        add_event(&conn, t, "key", "金鑰綁定電腦", &format!("{user_name} 的金鑰 ••••{tail} 綁定 {host}（{label}）"), Some(device_id), Some(company_id), None)?;
    }
    st.limiter.clear(&format!("enrollfail:{ip}"));
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    let (cv, config, hb_sec) = config_payload(&snap, company_id, device_id);
    Ok(Json(json!({
        "device_token": token,
        "device": { "id": device_id, "label": label },
        "company": { "id": company_id, "name": company.name, "utc_offset_min": company.offset },
        "user": { "name": user_name, "dept": dept },
        "key_tail": tail,
        "config_version": cv,
        "config": config,
        "heartbeat_sec": hb_sec,
        "server_time": rfc3339_utc(t),
    })))
}

// ------------------------------------------------------------------ heartbeat

pub async fn heartbeat(State(st): State<St>, DeviceAuth(dev): DeviceAuth, body: Bytes) -> ApiResult<Json<Value>> {
    if body.len() > MAX_JSON {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "心跳內容太大"));
    }
    let raw: Value = serde_json::from_slice(&body).map_err(|e| ApiError::bad(format!("JSON 格式不正確：{e}")))?;
    if !raw.is_object() {
        return Err(ApiError::bad("心跳內容必須是 JSON 物件"));
    }
    let hb: HbIn = serde_json::from_value(raw.clone()).map_err(|e| ApiError::bad(format!("心跳欄位不正確：{e}")))?;
    let new_state = match hb.state.as_deref() {
        Some(s @ ("active" | "idle" | "shutting_down")) => s.to_string(),
        _ => return Err(ApiError::bad("state 必須是 active、idle 或 shutting_down")),
    };
    // a device may not heartbeat more than once per 10 s unless its state changes (shutdown always passes)
    if new_state != "shutting_down" && dev.last_state.as_deref() == Some(new_state.as_str()) {
        if let Some(last) = dev.last_hb_at {
            let gap = now() - last;
            if (0..10).contains(&gap) {
                return Err(crate::server::rate_limited(10 - gap));
            }
        }
    }
    let conn = st.db.lock();
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    let t = snap.now;
    let s = snap.eff_settings(dev.company_id, dev.id);
    let g = logic::grace_sec(&s);
    let prev_state = dev.last_state.clone();
    let prev_hb = dev.hb();
    let prev_shut = prev_state.as_deref() == Some("shutting_down");
    let was_online = dev.last_hb_at.map(|x| t - x <= g).unwrap_or(false) && !prev_shut;
    let (did, cid) = (Some(dev.id), Some(dev.company_id));
    let ver = hb.app_version.as_deref().map(clean_version).filter(|v| !v.is_empty()).unwrap_or_else(|| dev.app_version.clone());

    // power / password transitions
    if new_state != "shutting_down" && !was_online {
        match (dev.last_hb_at, prev_shut) {
            (Some(last), false) => {
                add_event(&conn, t, "power", "恢復連線", &format!("失聯 {} 分鐘後恢復", (t - last) / 60), did, cid, None)?;
            }
            _ => {
                if prev_hb.as_ref().and_then(|h| h.reason.as_deref()) == Some("password_quit") {
                    add_event(&conn, t, "password", "重新開啟", "軟體重新開啟並繼續錄製", did, cid, None)?;
                } else {
                    add_event(&conn, t, "power", "開機", &format!("軟體啟動，版本 {}", if ver.is_empty() { "不明" } else { &ver }), did, cid, None)?;
                }
            }
        }
    }
    if new_state == "shutting_down" && !prev_shut {
        match hb.reason.as_deref() {
            Some("password_quit") => add_event(&conn, t, "password", "用密碼退出", "有人輸入密碼退出了軟體", did, cid, None)?,
            Some("system_shutdown") => add_event(&conn, t, "power", "正常關機", "關機前送出「我要關機了」", did, cid, None)?,
            _ => add_event(&conn, t, "power", "軟體已退出", "軟體結束前送出「我要結束了」", did, cid, None)?,
        }
    }
    if !ver.is_empty() && !dev.app_version.is_empty() && ver != dev.app_version {
        add_event(&conn, t, "power", "版本更新", &format!("{} → {}", dev.app_version, ver), did, cid, None)?;
    }
    // permissions
    let mut perm_since = Dev::json_map(&dev.perm_since);
    if let Some(p) = &hb.permissions {
        let prev = prev_hb.as_ref().and_then(|h| h.permissions.clone()).unwrap_or_default();
        let mut keys: Vec<&String> = p.keys().collect();
        keys.sort();
        for k in keys {
            let now_ok = p[k];
            let was = prev.get(k).copied();
            if !now_ok && was != Some(false) {
                perm_since.insert(k.clone(), json!(t));
                let title = if was == Some(true) { "權限被關閉" } else { "權限沒有開啟" };
                add_event(&conn, t, "perm", title, &format!("「{}」{}", logic::perm_name(k), if was == Some(true) { "被關閉" } else { "沒有開啟" }), did, cid, None)?;
            } else if now_ok && was == Some(false) {
                perm_since.remove(k);
                add_event(&conn, t, "perm", "權限已開啟", &format!("「{}」已重新開啟", logic::perm_name(k)), did, cid, None)?;
            }
        }
    }
    let state_since = if !was_online || prev_state.as_deref() != Some(new_state.as_str()) { t } else { dev.state_since.unwrap_or(t) };
    let os_family = if hb.permissions.is_some() && dev.os_family.is_empty() { "macos".to_string() } else { dev.os_family.clone() };
    conn.execute(
        "UPDATE devices SET last_hb_at=?1,last_state=?2,state_since=?3,last_payload=?4,app_version=?5,
           os=CASE WHEN ?6='' THEN os ELSE ?6 END, hostname=CASE WHEN ?7='' THEN hostname ELSE ?7 END,
           backlog_mb=COALESCE(?8,backlog_mb), paused=COALESCE(?9,paused), config_version_reported=COALESCE(?10,config_version_reported),
           perm_since=?11, lost_logged=0, os_family=?12 WHERE id=?13",
        params![
            t, new_state, state_since, raw.to_string(), ver,
            hb.os.as_deref().map(|x| clip(x, 128)).unwrap_or_default(),
            hb.hostname.as_deref().map(|x| clip(x, 128)).unwrap_or_default(),
            hb.backlog_mb.map(|b| b.max(0.0)), hb.paused.map(|p| p as i64), hb.config_version,
            Value::Object(perm_since).to_string(), os_family, dev.id
        ],
    )?;
    conn.execute("INSERT INTO hb_log(device_id,ts,state) VALUES(?1,?2,?3)", params![dev.id, t, new_state])?;
    // client-reported events
    for e in hb.events.iter().flatten().take(20) {
        let inserted = conn.execute(
            "INSERT OR IGNORE INTO client_events_seen(device_id,type,at,seen_at) VALUES(?1,?2,?3,?4)",
            params![dev.id, clip(&e.kind, 32), clip(&e.at, 40), t],
        )?;
        if inserted == 0 {
            continue;
        }
        let at = parse_rfc3339(&e.at).unwrap_or(t).clamp(t - 7 * 86400, t + 300);
        let detail = e.detail.as_deref().map(|d| clip(d, 300)).unwrap_or_default();
        match e.kind.as_str() {
            "error" => add_event(&conn, at, "error", "軟體回報錯誤", if detail.is_empty() { "（沒有說明）" } else { &detail }, did, cid, None)?,
            "upload_failed" => add_event(&conn, at, "upload", "上傳失敗", if detail.is_empty() { "上傳失敗，稍後重試" } else { &detail }, did, cid, None)?,
            "pause" => add_event(&conn, at, "power", "暫停錄製", if detail.is_empty() { "錄製已暫停" } else { &detail }, did, cid, None)?,
            "resume" => add_event(&conn, at, "power", "繼續錄製", if detail.is_empty() { "錄製已繼續" } else { &detail }, did, cid, None)?,
            _ => {}
        }
    }
    // evaluate with fresh data
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    if let Some(d) = logic::load_device(&conn, dev.id)? {
        logic::evaluate(&conn, &snap, &d)?;
    }
    let (cv, config, hb_sec) = config_payload(&snap, dev.company_id, dev.id);
    let commands: Vec<Value> = {
        let mut q = conn.prepare("SELECT id,kind,created_at FROM commands WHERE device_id=?1 AND result_at IS NULL AND created_at>?2 ORDER BY id")?;
        let rows = q.query_map(params![dev.id, t - 86400], |r| {
            Ok(json!({ "id": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?, "created_at": rfc3339_utc(r.get::<_, i64>(2)?) }))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = json!({ "server_time": rfc3339_utc(t), "config_version": cv, "commands": commands, "heartbeat_sec": hb_sec });
    if hb.config_version != Some(cv) {
        out["config"] = config;
    }
    Ok(Json(out))
}

// ------------------------------------------------------------------ commands

#[derive(Deserialize)]
pub struct CmdResult {
    ok: bool,
    #[serde(default)]
    message: Option<String>,
}

pub async fn command_result(State(st): State<St>, DeviceAuth(dev): DeviceAuth, Path(id): Path<i64>, J(b): J<CmdResult>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let n = conn.execute(
        "UPDATE commands SET result_at=?1, ok=?2, message=?3 WHERE id=?4 AND device_id=?5 AND result_at IS NULL",
        params![now(), b.ok as i64, b.message.as_deref().map(|m| clip(m, 500)), id, dev.id],
    )?;
    if n == 0 {
        let exists: Option<i64> = conn.query_row("SELECT id FROM commands WHERE id=?1 AND device_id=?2", params![id, dev.id], |r| r.get(0)).optional()?;
        if exists.is_none() {
            return Err(ApiError::not_found());
        }
    }
    Ok(Json(json!({})))
}

// ------------------------------------------------------------------ uploads

pub fn partial_path(data_dir: &FsPath, upload_id: &str) -> PathBuf {
    data_dir.join("uploads/.partial").join(format!("{upload_id}.part"))
}

pub fn package_path(data_dir: &FsPath, company_id: i64, device_id: i64, date: &str, package_id: &str) -> PathBuf {
    data_dir.join("uploads").join(company_id.to_string()).join(device_id.to_string()).join(date).join(format!("{package_id}.zip"))
}

pub fn disk_space(path: &FsPath) -> Option<(u64, u64)> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut s: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c.as_ptr(), &mut s) };
    if rc != 0 {
        return None;
    }
    #[allow(clippy::unnecessary_cast)]
    let total = s.f_blocks as u64 * s.f_frsize as u64;
    #[allow(clippy::unnecessary_cast)]
    let free = s.f_bavail as u64 * s.f_frsize as u64;
    Some((total, free))
}

#[derive(Deserialize)]
pub struct UpIn {
    package_id: String,
    date: String,
    size: i64,
    sha256: String,
}

struct UpRow {
    id: String,
    device_id: i64,
    company_id: i64,
    package_id: String,
    date: String,
    size: i64,
    sha256: String,
    received: i64,
    status: String,
}

fn load_upload(conn: &rusqlite::Connection, id: &str) -> rusqlite::Result<Option<UpRow>> {
    conn.query_row(
        "SELECT id,device_id,company_id,package_id,date,size,sha256,received,status FROM uploads WHERE id=?1",
        [id],
        |r| {
            Ok(UpRow {
                id: r.get(0)?,
                device_id: r.get(1)?,
                company_id: r.get(2)?,
                package_id: r.get(3)?,
                date: r.get(4)?,
                size: r.get(5)?,
                sha256: r.get(6)?,
                received: r.get(7)?,
                status: r.get(8)?,
            })
        },
    )
    .optional()
}

fn file_len(p: &FsPath) -> i64 {
    std::fs::metadata(p).map(|m| m.len() as i64).unwrap_or(0)
}

pub async fn upload_open(State(st): State<St>, DeviceAuth(dev): DeviceAuth, J(b): J<UpIn>) -> ApiResult<Json<Value>> {
    if !valid_package_id(&b.package_id) {
        return Err(ApiError::bad("package_id 只能用英數字、- 和 _，最多 64 字"));
    }
    if !valid_date(&b.date) {
        return Err(ApiError::bad("date 必須是 YYYY-MM-DD"));
    }
    let sha = b.sha256.trim().to_lowercase();
    if sha.len() != 64 || !sha.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::bad("sha256 必須是 64 個十六進位字元"));
    }
    if b.size <= 0 {
        return Err(ApiError::bad("size 必須大於 0"));
    }
    if b.size > MAX_PACKAGE {
        return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large", "單一包不能超過 4 GiB"));
    }
    let conn = st.db.lock();
    let existing: Option<String> = conn
        .query_row("SELECT id FROM uploads WHERE device_id=?1 AND package_id=?2", params![dev.id, b.package_id], |r| r.get(0))
        .optional()?;
    let reply = |id: &str, received: i64, status: &str| json!({ "upload_id": id, "received": received, "status": status, "max_chunk": MAX_CHUNK });
    if let Some(id) = existing {
        let row = load_upload(&conn, &id)?.ok_or_else(ApiError::not_found)?;
        if row.size != b.size || row.sha256 != sha {
            return Err(ApiError::conflict("package_conflict", "同一個 package_id 的大小或 sha256 不一樣"));
        }
        if row.status == "complete" {
            return Ok(Json(reply(&row.id, row.size, "complete")));
        }
        let actual = file_len(&partial_path(&st.cfg.data_dir, &row.id)).min(row.size);
        if actual != row.received {
            conn.execute("UPDATE uploads SET received=?1 WHERE id=?2", params![actual, row.id])?;
        }
        return Ok(Json(reply(&row.id, actual, "partial")));
    }
    let open_n: i64 = conn.query_row("SELECT COUNT(*) FROM uploads WHERE device_id=?1 AND status='partial'", [dev.id], |r| r.get(0))?;
    if open_n >= 8 {
        return Err(ApiError::new(StatusCode::TOO_MANY_REQUESTS, "too_many_open_uploads", "未完成的上傳太多，請先把進行中的傳完").with(json!({ "retry_after_sec": 60 })));
    }
    // reserve the bytes every unfinished upload may still write
    let pending: i64 = conn.query_row("SELECT COALESCE(SUM(size-received),0) FROM uploads WHERE status='partial'", [], |r| r.get(0))?;
    if let Some((_, free)) = disk_space(&st.cfg.data_dir) {
        if (free as i64) < b.size + pending + (1 << 30) {
            return Err(ApiError::new(StatusCode::INSUFFICIENT_STORAGE, "insufficient_storage", "伺服器硬碟空間不足"));
        }
    }
    let id = random_hex(16);
    let t = now();
    conn.execute(
        "INSERT INTO uploads(id,device_id,company_id,package_id,date,size,sha256,received,status,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,0,'partial',?8,?8)",
        params![id, dev.id, dev.company_id, b.package_id, b.date, b.size, sha, t],
    )?;
    Ok(Json(reply(&id, 0, "partial")))
}

/// Marks an upload busy for the lifetime of the guard.
struct Busy<'a> {
    st: &'a St,
    id: String,
}

impl<'a> Busy<'a> {
    fn take(st: &'a St, id: &str) -> ApiResult<Busy<'a>> {
        let mut g = st.busy_uploads.lock().unwrap_or_else(|p| p.into_inner());
        if !g.insert(id.to_string()) {
            return Err(ApiError::conflict("busy", "這個上傳正在進行中"));
        }
        Ok(Busy { st, id: id.to_string() })
    }
}

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        let mut g = self.st.busy_uploads.lock().unwrap_or_else(|p| p.into_inner());
        g.remove(&self.id);
    }
}

#[derive(Deserialize)]
pub struct OffsetQ {
    offset: i64,
}

fn owned_upload(st: &St, dev: &Dev, id: &str) -> ApiResult<UpRow> {
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ApiError::not_found());
    }
    let conn = st.db.lock();
    let row = load_upload(&conn, id)?.ok_or_else(ApiError::not_found)?;
    if row.device_id != dev.id {
        return Err(ApiError::not_found());
    }
    Ok(row)
}

fn set_received(st: &St, id: &str, received: i64) -> ApiResult<()> {
    let conn = st.db.lock();
    conn.execute("UPDATE uploads SET received=?1, updated_at=?2 WHERE id=?3", params![received, now(), id])?;
    Ok(())
}

pub async fn upload_put(
    State(st): State<St>,
    DeviceAuth(dev): DeviceAuth,
    Path(id): Path<String>,
    Query(q): Query<OffsetQ>,
    headers: axum::http::HeaderMap,
    body: Body,
) -> ApiResult<Json<Value>> {
    owned_upload(&st, &dev, &id)?;
    let _busy = Busy::take(&st, &id)?;
    let row = owned_upload(&st, &dev, &id)?;
    if row.status == "complete" {
        return Err(ApiError::conflict("already_complete", "這個包已經上傳完成").with(json!({ "received": row.size })));
    }
    let path = partial_path(&st.cfg.data_dir, &id);
    let actual = file_len(&path).min(row.size);
    if actual != row.received {
        set_received(&st, &id, actual)?;
    }
    if q.offset != actual {
        return Err(ApiError::conflict("offset_mismatch", "offset 跟伺服器已收到的位置不一樣").with(json!({ "received": actual })));
    }
    // reject whole chunks that are too big up front (a chunk is accepted entirely, or partially only when the connection drops)
    let too_big = |received: i64| ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "chunk_too_large", "單次最多 8 MiB").with(json!({ "received": received }));
    let too_much = |received: i64| ApiError::new(StatusCode::BAD_REQUEST, "too_much_data", "資料超過宣告的大小").with(json!({ "received": received }));
    if let Some(cl) = headers.get(axum::http::header::CONTENT_LENGTH).and_then(|v| v.to_str().ok()).and_then(|v| v.parse::<i64>().ok()) {
        if cl > MAX_CHUNK as i64 {
            return Err(too_big(actual));
        }
        if actual + cl > row.size {
            return Err(too_much(actual));
        }
    }
    if let Some(parent) = path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let mut f = tokio::fs::OpenOptions::new().create(true).write(true).truncate(false).open(&path).await?;
    f.set_len(actual as u64).await?;
    f.seek(std::io::SeekFrom::Start(actual as u64)).await?;
    let mut written: i64 = 0;
    let mut stream = body.into_data_stream();
    let mut overflow: Option<ApiError> = None;
    let mut dropped = false;
    while let Some(chunk) = stream.next().await {
        let chunk = match chunk {
            Ok(c) => c,
            Err(e) => {
                tracing::info!("upload {id}: connection dropped after {written} bytes: {e}");
                dropped = true;
                break;
            }
        };
        let n = chunk.len() as i64;
        if written + n > MAX_CHUNK as i64 {
            overflow = Some(too_big(actual));
            break;
        }
        if actual + written + n > row.size {
            overflow = Some(too_much(actual));
            break;
        }
        if let Err(e) = f.write_all(&chunk).await {
            let _ = f.set_len(actual as u64).await;
            set_received(&st, &id, actual)?;
            return Err(ApiError::internal(e));
        }
        written += n;
    }
    if let Some(e) = overflow {
        // discard the whole chunk
        let _ = f.set_len(actual as u64).await;
        drop(f);
        set_received(&st, &id, actual)?;
        return Err(e);
    }
    let _ = f.flush().await;
    drop(f);
    let received = actual + written;
    set_received(&st, &id, received)?;
    if dropped {
        return Err(ApiError::bad("連線中斷").with(json!({ "received": received })));
    }
    Ok(Json(json!({ "received": received })))
}

pub async fn upload_complete(State(st): State<St>, DeviceAuth(dev): DeviceAuth, Path(id): Path<String>) -> ApiResult<Json<Value>> {
    owned_upload(&st, &dev, &id)?;
    let _busy = Busy::take(&st, &id)?;
    let row = owned_upload(&st, &dev, &id)?;
    if row.status == "complete" {
        return Ok(Json(json!({ "ok": true })));
    }
    let path = partial_path(&st.cfg.data_dir, &id);
    let actual = file_len(&path);
    if actual != row.size {
        set_received(&st, &id, actual.min(row.size))?;
        return Err(ApiError::conflict("incomplete", "還沒收完").with(json!({ "received": actual.min(row.size) })));
    }
    let dest = package_path(&st.cfg.data_dir, row.company_id, row.device_id, &row.date, &row.package_id);
    let db = st.db.clone();
    // spawn_blocking runs to the end even if the client disconnects, so file and DB never disagree
    let ok = tokio::task::spawn_blocking(move || -> Result<bool, String> {
        use sha2::{Digest, Sha256};
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| e.to_string())?;
        let mut h = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = f.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            h.update(&buf[..n]);
        }
        let t = now();
        if hex::encode(h.finalize()) != row.sha256 {
            let _ = std::fs::remove_file(&path);
            let conn = db.lock();
            conn.execute("UPDATE uploads SET received=0, updated_at=?1 WHERE id=?2", params![t, row.id]).map_err(|e| e.to_string())?;
            add_event(&conn, t, "upload", "上傳校驗失敗", &format!("包 {} 的 sha256 不符，已要求重傳", row.package_id), Some(row.device_id), Some(row.company_id), None)
                .map_err(|e| e.to_string())?;
            return Ok(false);
        }
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        let parent = dest.parent().ok_or("bad destination")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        std::fs::rename(&path, &dest).map_err(|e| e.to_string())?;
        if let Ok(d) = std::fs::File::open(parent) {
            let _ = d.sync_all();
        }
        let conn = db.lock();
        conn.execute("UPDATE uploads SET status='complete', received=size, completed_at=?1, updated_at=?1 WHERE id=?2", params![t, row.id])
            .map_err(|e| e.to_string())?;
        Ok(true)
    })
    .await?
    .map_err(ApiError::internal)?;
    if !ok {
        return Err(ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "sha256_mismatch", "sha256 不符，請重新上傳"));
    }
    Ok(Json(json!({ "ok": true })))
}
