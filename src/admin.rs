//! Admin API for the web UI (API.md §5). Every query is filtered by the caller's company.
use crate::db::{add_event, meta_get, next_counter};
use crate::device_api::package_path;
use crate::logic::{self, Company, Ctx, Dev, Snap};
use crate::server::{self, Admin, AdminAny, St, User, J};
use crate::settings;
use crate::storage;
use crate::util::*;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::SaltString;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier};
use axum::body::Body;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use rusqlite::{params, Connection, OptionalExtension, ToSql};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;

// ------------------------------------------------------------------ passwords

pub fn hash_password(pw: &str) -> Result<String, String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default().hash_password(pw.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
}

pub fn verify_password(pw: &str, hash: &str) -> bool {
    match PasswordHash::new(hash) {
        Ok(h) => Argon2::default().verify_password(pw.as_bytes(), &h).is_ok(),
        Err(_) => false,
    }
}

/// Hash used for unknown usernames so a failed login takes the same time either way.
fn dummy_hash() -> &'static str {
    static H: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    H.get_or_init(|| hash_password("not-a-real-password").unwrap_or_default())
}

pub fn valid_username(u: &str) -> bool {
    (1..=32).contains(&u.len()) && u.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

fn check_new_password(pw: &str) -> ApiResult<()> {
    let n = pw.chars().count();
    if n < 8 {
        return Err(ApiError::bad("密碼至少 8 個字元"));
    }
    if n > 128 {
        return Err(ApiError::bad("密碼最多 128 個字元"));
    }
    Ok(())
}

fn text(s: &str, max: usize, what: &str, required: bool) -> ApiResult<String> {
    let t: String = s.trim().chars().filter(|c| !c.is_control()).collect();
    if required && t.is_empty() {
        return Err(ApiError::bad(format!("請填寫{what}")));
    }
    if t.chars().count() > max {
        return Err(ApiError::bad(format!("{what}最多 {max} 個字")));
    }
    Ok(t)
}

// ------------------------------------------------------------------ helpers

fn platform_only(u: &User) -> ApiResult<()> {
    if u.is_platform() {
        Ok(())
    } else {
        Err(ApiError::forbidden())
    }
}

fn dev_access(conn: &Connection, u: &User, id: i64) -> ApiResult<Dev> {
    let d = logic::load_device(conn, id)?.ok_or_else(ApiError::not_found)?;
    if !u.can_company(d.company_id) {
        return Err(ApiError::not_found());
    }
    Ok(d)
}

fn company_access(snap: &Snap, u: &User, id: i64) -> ApiResult<Company> {
    let c = snap.companies.get(&id).cloned().ok_or_else(ApiError::not_found)?;
    if !u.can_company(id) {
        return Err(ApiError::not_found());
    }
    Ok(c)
}

fn snap(st: &St, conn: &Connection) -> ApiResult<Snap> {
    Ok(Snap::load(conn, st.cfg.display_offset_min)?)
}

fn attached_devices(conn: &Connection, u: &User) -> rusqlite::Result<Vec<Dev>> {
    match u.scope() {
        None => logic::load_devices(conn, "d.detached_at IS NULL", &[]),
        Some(c) => logic::load_devices(conn, "d.detached_at IS NULL AND d.company_id=?1", &[&c as &dyn ToSql]),
    }
}

fn open_alerts(conn: &Connection, u: &User) -> rusqlite::Result<i64> {
    conn.query_row("SELECT COUNT(*) FROM alerts WHERE open=1 AND (?1 IS NULL OR company_id=?1)", [u.scope()], |r| r.get(0))
}

fn scope_name(snap: &Snap, conn: &Connection, scope: &str) -> String {
    if scope == "all" {
        return "平台預設（全部電腦）".into();
    }
    if let Some(c) = scope.strip_prefix("company:").and_then(|x| x.parse::<i64>().ok()) {
        return snap.companies.get(&c).map(|c| c.short()).unwrap_or_else(|| scope.to_string());
    }
    if let Some(d) = scope.strip_prefix("device:").and_then(|x| x.parse::<i64>().ok()) {
        if let Ok(Some(dev)) = logic::load_device(conn, d) {
            return format!("{} {}", dev.label, dev.user_name);
        }
    }
    scope.to_string()
}

fn with_cookie(body: Value, cookie: axum::http::HeaderValue) -> Response {
    let mut res = Json(body).into_response();
    res.headers_mut().insert(header::SET_COOKIE, cookie);
    res
}

// ------------------------------------------------------------------ auth

#[derive(Deserialize)]
pub struct LoginIn {
    username: String,
    password: String,
}

pub async fn login(State(st): State<St>, ConnectInfo(addr): ConnectInfo<SocketAddr>, J(b): J<LoginIn>) -> ApiResult<Response> {
    let ip = ip_key(addr.ip());
    st.limiter.hit(&format!("login:{ip}"), 10, 60)?;
    let uname = b.username.trim().to_lowercase();
    let fail_key = format!("loginfail:{uname}");
    st.limiter.check(&fail_key, 5, 60)?;
    let row: Option<(i64, Option<String>)> = {
        let conn = st.db.lock();
        conn.query_row("SELECT id,password_hash FROM users WHERE username=?1", [&uname], |r| Ok((r.get(0)?, r.get(1)?))).optional()?
    };
    let pw = b.password.clone();
    let hash = row.as_ref().and_then(|r| r.1.clone());
    let ok = tokio::task::spawn_blocking(move || match hash {
        Some(h) => verify_password(&pw, &h),
        None => {
            let _ = verify_password(&pw, dummy_hash());
            false
        }
    })
    .await?;
    if !ok {
        st.limiter.record(&fail_key);
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "bad_credentials", "帳號或密碼不正確"));
    }
    let uid = row.map(|r| r.0).unwrap_or(0);
    let conn = st.db.lock();
    let (user, active) = server::load_user(&conn, uid)?.ok_or_else(ApiError::not_found)?;
    if !active {
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "bad_credentials", "帳號已停用"));
    }
    st.limiter.clear(&fail_key);
    let token = server::create_session(&conn, user.id)?;
    Ok(with_cookie(json!({ "user": user.json() }), server::session_cookie(&token)))
}

pub async fn logout(State(st): State<St>, headers: HeaderMap) -> ApiResult<Response> {
    if let Some(tok) = server::cookie_from_headers(&headers, server::SESSION_COOKIE) {
        let conn = st.db.lock();
        conn.execute("DELETE FROM sessions WHERE token_hash=?1", [sha256_hex(tok.as_bytes())])?;
    }
    Ok(with_cookie(json!({}), server::clear_cookie()))
}

pub async fn me(State(st): State<St>, AdminAny(u): AdminAny) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let n = open_alerts(&conn, &u)?;
    Ok(Json(json!({
        "user": u.json(),
        "server": { "version": env!("CARGO_PKG_VERSION"), "display_utc_offset_min": st.cfg.display_offset_min },
        "open_alerts": n,
    })))
}

#[derive(Deserialize)]
pub struct PwIn {
    old_password: String,
    new_password: String,
}

pub async fn change_password(State(st): State<St>, AdminAny(u): AdminAny, headers: HeaderMap, J(b): J<PwIn>) -> ApiResult<Json<Value>> {
    check_new_password(&b.new_password)?;
    if b.new_password == b.old_password {
        return Err(ApiError::bad("新密碼不能跟舊密碼一樣"));
    }
    st.limiter.hit(&format!("pwchange:{}", u.id), 10, 300)?;
    let hash: Option<String> = {
        let conn = st.db.lock();
        conn.query_row("SELECT password_hash FROM users WHERE id=?1", [u.id], |r| r.get(0))?
    };
    let (old, new) = (b.old_password.clone(), b.new_password.clone());
    let res = tokio::task::spawn_blocking(move || {
        let ok = hash.map(|h| verify_password(&old, &h)).unwrap_or(false);
        (ok, hash_password(&new))
    })
    .await?;
    if !res.0 {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "bad_credentials", "舊密碼不正確"));
    }
    let newhash = res.1.map_err(ApiError::internal)?;
    let conn = st.db.lock();
    conn.execute("UPDATE users SET password_hash=?1, must_change_password=0 WHERE id=?2", params![newhash, u.id])?;
    // sign out every other session of this user
    let current = server::cookie_from_headers(&headers, server::SESSION_COOKIE).map(|t| sha256_hex(t.as_bytes())).unwrap_or_default();
    conn.execute("DELETE FROM sessions WHERE user_id=?1 AND token_hash!=?2", params![u.id, current])?;
    let (user, _) = server::load_user(&conn, u.id)?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "user": user.json() })))
}

fn setup_user(conn: &Connection, token: &str) -> ApiResult<(i64, String, String, Option<String>)> {
    let th = sha256_hex(token.as_bytes());
    conn.query_row(
        "SELECT u.id,u.username,u.display_name,c.name FROM users u LEFT JOIN companies c ON c.id=u.company_id
         WHERE u.setup_token_hash=?1 AND u.setup_expires>?2 AND u.active=1",
        params![th, now()],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .optional()?
    .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "not_found", "設定連結無效或已過期，請向平台管理員索取新的連結"))
}

pub async fn setup_info(State(st): State<St>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path(token): Path<String>) -> ApiResult<Json<Value>> {
    st.limiter.hit(&format!("setup:{}", ip_key(addr.ip())), 30, 60)?;
    let conn = st.db.lock();
    let (_, username, display_name, company) = setup_user(&conn, &token)?;
    Ok(Json(json!({ "username": username, "display_name": display_name, "company_name": company })))
}

#[derive(Deserialize)]
pub struct SetupIn {
    password: String,
}

pub async fn setup_finish(State(st): State<St>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Path(token): Path<String>, J(b): J<SetupIn>) -> ApiResult<Response> {
    st.limiter.hit(&format!("setup:{}", ip_key(addr.ip())), 30, 60)?;
    check_new_password(&b.password)?;
    let uid = {
        let conn = st.db.lock();
        setup_user(&conn, &token)?.0
    };
    let pw = b.password.clone();
    let h = tokio::task::spawn_blocking(move || hash_password(&pw)).await?.map_err(ApiError::internal)?;
    let conn = st.db.lock();
    let n = conn.execute(
        "UPDATE users SET password_hash=?1, must_change_password=0, setup_token_hash=NULL, setup_expires=NULL WHERE id=?2 AND setup_token_hash=?3",
        params![h, uid, sha256_hex(token.as_bytes())],
    )?;
    if n == 0 {
        return Err(ApiError::not_found());
    }
    conn.execute("DELETE FROM sessions WHERE user_id=?1", [uid])?;
    let (user, active) = server::load_user(&conn, uid)?.ok_or_else(ApiError::not_found)?;
    if !active {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "forbidden", "公司帳號已停用"));
    }
    let token = server::create_session(&conn, uid)?;
    Ok(with_cookie(json!({ "user": user.json() }), server::session_cookie(&token)))
}

pub async fn badge(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    Ok(Json(json!({ "open_alerts": open_alerts(&conn, &u)? })))
}

// ------------------------------------------------------------------ overview & devices

pub async fn overview(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let ups = logic::upload_stats(&conn, &snap)?;
    let hbs = logic::load_hb_points(&conn, Ctx::hb_since(&snap), None)?;
    let ctx = Ctx { snap: &snap, ups: &ups, hbs: &hbs };
    let devs = attached_devices(&conn, &u)?;
    let devices: Vec<Value> = devs.iter().map(|d| logic::summary(&ctx, d)).collect();
    let mut cs: Vec<&Company> = snap.companies.values().filter(|c| u.can_company(c.id)).collect();
    cs.sort_by_key(|c| c.id);
    let rules = snap.eff_rules(u.scope());
    Ok(Json(json!({
        "now": snap.now, "display_utc_offset_min": snap.disp_off,
        "latest_version": match u.scope() { None => snap.latest_version.clone(), Some(c) => snap.latest_for(c).to_string() },
        "thresholds": { "backlog_mb": settings::rule_of(&rules, "backlog").threshold },
        "companies": cs.iter().map(|c| c.brief()).collect::<Vec<_>>(),
        "devices": devices,
    })))
}

pub async fn device_detail(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let dev = dev_access(&conn, &u, id)?;
    let snap = snap(&st, &conn)?;
    let ups = logic::upload_stats(&conn, &snap)?;
    let hbs = logic::load_hb_points(&conn, Ctx::hb_since(&snap), Some(dev.id))?;
    let ctx = Ctx { snap: &snap, ups: &ups, hbs: &hbs };
    let mut v = logic::summary(&ctx, &dev);
    let hb = dev.hb();
    let key: Option<(i64, String, String)> =
        conn.query_row("SELECT id,tail,status FROM access_keys WHERE id=?1", [dev.key_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
    let perm_since = Dev::json_map(&dev.perm_since);
    let permissions = hb.as_ref().and_then(|h| h.permissions.as_ref()).map(|p| {
        let mut m = Map::new();
        for (k, _) in logic::PERM_NAMES {
            if let Some(ok) = p.get(*k) {
                m.insert(k.to_string(), json!({ "ok": ok, "since": perm_since.get(*k).cloned().unwrap_or(Value::Null) }));
            }
        }
        for (k, ok) in p {
            if !m.contains_key(k) {
                m.insert(k.clone(), json!({ "ok": ok, "since": perm_since.get(k).cloned().unwrap_or(Value::Null) }));
            }
        }
        Value::Object(m)
    });
    let s = snap.eff_settings(dev.company_id, dev.id);
    // recent uploads + reported failures
    let mut recent: Vec<(i64, Value)> = Vec::new();
    {
        let mut q = conn.prepare(
            "SELECT COALESCE(completed_at,updated_at),CASE WHEN status='complete' THEN size ELSE received END,status,package_id
             FROM uploads WHERE device_id=?1 ORDER BY COALESCE(completed_at,updated_at) DESC LIMIT 10",
        )?;
        let rows = q.query_map([dev.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))?;
        for row in rows {
            let (at, bytes, status, pid) = row?;
            let note = if status == "partial" { format!("{pid}：傳送中或中斷，可續傳") } else { pid };
            recent.push((at, json!({ "at": at, "bytes": bytes, "status": status, "note": note })));
        }
        let mut q = conn.prepare("SELECT at,text FROM events WHERE device_id=?1 AND type='upload' AND title IN ('上傳失敗','上傳校驗失敗') ORDER BY at DESC LIMIT 10")?;
        let rows = q.query_map([dev.id], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (at, t) = row?;
            recent.push((at, json!({ "at": at, "bytes": 0, "status": "failed", "note": t })));
        }
    }
    recent.sort_by(|a, b| b.0.cmp(&a.0));
    recent.truncate(10);
    let d0 = day_start(snap.now, snap.disp_off);
    let events_today = query_events(&conn, &u, None, Some(dev.id), 200, None, Some(d0))?;
    let commands: Vec<Value> = {
        let mut q = conn.prepare("SELECT id,kind,created_at,created_by,result_at,ok,message FROM commands WHERE device_id=?1 ORDER BY id DESC LIMIT 10")?;
        let rows = q.query_map([dev.id], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?, "kind": r.get::<_, String>(1)?, "created_at": r.get::<_, i64>(2)?, "created_by": r.get::<_, String>(3)?,
                "result_at": r.get::<_, Option<i64>>(4)?, "ok": r.get::<_, Option<i64>>(5)?.map(|x| x != 0), "message": r.get::<_, Option<String>>(6)?,
            }))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let raw = dev.last_payload.as_deref().and_then(|p| serde_json::from_str::<Value>(p).ok());
    let o = v.as_object_mut().ok_or_else(|| ApiError::internal("summary"))?;
    o.insert("key".into(), key.map(|(id, tail, status)| json!({ "id": id, "tail": tail, "status": status })).unwrap_or(Value::Null));
    o.insert("detached_at".into(), json!(dev.detached_at));
    o.insert("permissions".into(), permissions.unwrap_or(Value::Null));
    o.insert("autostart".into(), json!(hb.as_ref().and_then(|h| h.autostart)));
    o.insert("password_set".into(), json!(hb.as_ref().and_then(|h| h.password_set)));
    o.insert("settings".into(), Value::Object(s));
    o.insert("config_version".into(), json!(snap.config_version(dev.company_id, dev.id)));
    o.insert("config_version_reported".into(), json!(dev.config_version_reported));
    o.insert("company_utc_offset_min".into(), json!(snap.offset_of(dev.company_id)));
    o.insert("recent_uploads".into(), Value::Array(recent.into_iter().map(|x| x.1).collect()));
    o.insert("events_today".into(), Value::Array(events_today));
    o.insert("commands".into(), Value::Array(commands));
    o.insert("last_heartbeat_raw".into(), raw.unwrap_or(Value::Null));
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct CmdIn {
    kind: String,
}

fn command_label(k: &str) -> &'static str {
    match k {
        "upload_now" => "要求立即上傳",
        "recheck" => "要求重新做一次功能檢查",
        "pause" => "要求暫停錄製",
        "resume" => "要求繼續錄製",
        _ => "指令",
    }
}

pub async fn device_command(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, J(b): J<CmdIn>) -> ApiResult<Json<Value>> {
    if !matches!(b.kind.as_str(), "upload_now" | "recheck" | "pause" | "resume") {
        return Err(ApiError::bad("不認得的指令"));
    }
    let conn = st.db.lock();
    let dev = dev_access(&conn, &u, id)?;
    let snap = snap(&st, &conn)?;
    let s = snap.eff_settings(dev.company_id, dev.id);
    if logic::device_state(&snap, &dev, &s).state != "online" {
        return Err(ApiError::conflict("device_offline", "這台電腦現在不在線，開機後才收得到指令"));
    }
    let t = now();
    let actor = u.actor();
    conn.execute("INSERT INTO commands(device_id,kind,created_at,created_by) VALUES(?1,?2,?3,?4)", params![dev.id, b.kind, t, actor])?;
    let cid = conn.last_insert_rowid();
    add_event(&conn, t, "setting", "遠端指令", &format!("{actor} {}", command_label(&b.kind)), Some(dev.id), Some(dev.company_id), Some(&actor))?;
    Ok(Json(json!({ "id": cid })))
}

pub async fn package_dates(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let dev = dev_access(&conn, &u, id)?;
    let mut q = conn.prepare("SELECT date,COUNT(*),SUM(size) FROM uploads WHERE device_id=?1 AND status='complete' GROUP BY date ORDER BY date DESC LIMIT 90")?;
    let rows = q.query_map([dev.id], |r| Ok(json!({ "date": r.get::<_, String>(0)?, "count": r.get::<_, i64>(1)?, "bytes": r.get::<_, i64>(2)? })))?;
    Ok(Json(Value::Array(rows.collect::<rusqlite::Result<_>>()?)))
}

#[derive(Deserialize)]
pub struct DateQ {
    date: String,
}

/// Complete packages of one record date. Nothing left for a date past the retention period → 410 `expired`.
fn day_packages(st: &St, conn: &Connection, dev: &Dev, date: &str) -> ApiResult<Vec<(String, String, i64, i64)>> {
    if !valid_date(date) {
        return Err(ApiError::bad("date 必須是 YYYY-MM-DD"));
    }
    let mut q = conn.prepare("SELECT id,package_id,size,completed_at FROM uploads WHERE device_id=?1 AND date=?2 AND status='complete' ORDER BY completed_at, package_id")?;
    let rows = q.query_map(params![dev.id, date], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
    let list: Vec<(String, String, i64, i64)> = rows.collect::<rusqlite::Result<_>>()?;
    if list.is_empty() && storage::is_expired(conn, now(), st.cfg.display_offset_min, date)? {
        return Err(storage::expired_error());
    }
    Ok(list)
}

pub async fn packages(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, Query(q): Query<DateQ>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let dev = dev_access(&conn, &u, id)?;
    let list = day_packages(&st, &conn, &dev, &q.date)?;
    Ok(Json(Value::Array(
        list.into_iter()
            .map(|(uid, pid, size, at)| json!({ "upload_id": uid, "package_id": pid, "date": q.date, "bytes": size, "completed_at": at }))
            .collect(),
    )))
}

async fn file_response(path: PathBuf, filename: &str, delete_after_open: bool) -> ApiResult<Response> {
    let f = tokio::fs::File::open(&path).await.map_err(|_| ApiError::not_found())?;
    let len = f.metadata().await?.len();
    if delete_after_open {
        let _ = tokio::fs::remove_file(&path).await;
    }
    let body = Body::from_stream(tokio_util::io::ReaderStream::with_capacity(f, 256 * 1024));
    Response::builder()
        .header(header::CONTENT_TYPE, "application/zip")
        .header(header::CONTENT_LENGTH, len)
        .header(header::CONTENT_DISPOSITION, format!("attachment; filename=\"{filename}\""))
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .map_err(ApiError::internal)
}

pub async fn package_download(State(st): State<St>, Admin(u): Admin, Path((id, upload_id)): Path<(i64, String)>) -> ApiResult<Response> {
    let (path, name) = {
        let conn = st.db.lock();
        let dev = dev_access(&conn, &u, id)?;
        let row: Option<(String, String, i64, i64)> = conn
            .query_row(
                "SELECT package_id,date,company_id,device_id FROM uploads WHERE id=?1 AND device_id=?2 AND status='complete'",
                params![upload_id, dev.id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?;
        let (pid, date, cid, did) = row.ok_or_else(ApiError::not_found)?;
        (package_path(&st.cfg.data_dir, cid, did, &date, &pid), format!("{}_{}_{}.zip", dev.label, date, pid))
    };
    file_response(path, &name, false).await
}

pub async fn day_download(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, Query(q): Query<DateQ>) -> ApiResult<Response> {
    let (files, name) = {
        let conn = st.db.lock();
        let dev = dev_access(&conn, &u, id)?;
        let list = day_packages(&st, &conn, &dev, &q.date)?;
        if list.is_empty() {
            return Err(ApiError::not_found());
        }
        let files: Vec<(String, PathBuf)> = list
            .into_iter()
            .map(|(_, pid, _, _)| (pid.clone(), package_path(&st.cfg.data_dir, dev.company_id, dev.id, &q.date, &pid)))
            .collect();
        (files, format!("{}_{}.zip", dev.label, q.date))
    };
    let _slot = st.bundle_slots.try_acquire().map_err(|_| ApiError::new(StatusCode::TOO_MANY_REQUESTS, "busy", "同時打包的下載太多，請稍後再試"))?;
    let total: u64 = files.iter().map(|(_, p)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum();
    if let Some(d) = st.disk() {
        if d.free < total + (1 << 30) {
            return Err(ApiError::new(StatusCode::INSUFFICIENT_STORAGE, "insufficient_storage", "伺服器硬碟空間不足，無法打包；請改用單包下載"));
        }
    }
    let tmp = st.cfg.data_dir.join("tmp").join(format!("{}.zip", random_hex(12)));
    let tmp2 = tmp.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        if let Some(p) = tmp2.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let total: u64 = files.iter().map(|(_, p)| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)).sum();
        let out = std::fs::File::create(&tmp2).map_err(|e| e.to_string())?;
        let mut zw = zip::ZipWriter::new(out);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Stored)
            .large_file(total > 0xF000_0000);
        for (pid, p) in files {
            zw.start_file(format!("{pid}.zip"), opts).map_err(|e| e.to_string())?;
            let mut f = std::fs::File::open(&p).map_err(|e| e.to_string())?;
            std::io::copy(&mut f, &mut zw).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
        Ok(())
    })
    .await?
    .map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        ApiError::internal(e)
    })?;
    file_response(tmp, &name, true).await
}

// ------------------------------------------------------------------ alerts

#[derive(Deserialize)]
pub struct AlertQ {
    #[serde(default)]
    status: Option<String>,
}

pub async fn alerts(State(st): State<St>, Admin(u): Admin, Query(q): Query<AlertQ>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let open = q.status.as_deref() != Some("closed");
    // device alerts need their device; server alerts (device_id = company_id = 0) have none and only
    // platform admins see them (a company admin's filter company_id=<own id> never matches 0)
    let sql = if open {
        "SELECT a.id,a.device_id,d.label,k.user_name,a.company_id,a.rule,a.item,a.severity,a.title,a.body,a.since,a.closed_at,a.closed_reason
         FROM alerts a LEFT JOIN devices d ON d.id=a.device_id LEFT JOIN access_keys k ON k.id=d.key_id
         WHERE a.open=1 AND (?1 IS NULL OR a.company_id=?1) AND (a.device_id=0 OR d.id IS NOT NULL)
         ORDER BY CASE a.severity WHEN 'crit' THEN 0 ELSE 1 END, a.since DESC LIMIT 500"
    } else {
        "SELECT a.id,a.device_id,d.label,k.user_name,a.company_id,a.rule,a.item,a.severity,a.title,a.body,a.since,a.closed_at,a.closed_reason
         FROM alerts a LEFT JOIN devices d ON d.id=a.device_id LEFT JOIN access_keys k ON k.id=d.key_id
         WHERE a.open=0 AND a.closed_at>=?2 AND (?1 IS NULL OR a.company_id=?1) AND (a.device_id=0 OR d.id IS NOT NULL)
         ORDER BY a.closed_at DESC LIMIT 500"
    };
    let mut st2 = conn.prepare(sql)?;
    let since = now() - 30 * 86400;
    let map = |r: &rusqlite::Row| -> rusqlite::Result<Value> {
        let server = r.get::<_, i64>(1)? == storage::SERVER_SCOPE;
        let opt = |v: i64| if server { Value::Null } else { json!(v) };
        Ok(json!({
            "id": r.get::<_, i64>(0)?, "scope": if server { "server" } else { "device" },
            "device_id": opt(r.get::<_, i64>(1)?), "device_label": r.get::<_, Option<String>>(2)?, "user_name": r.get::<_, Option<String>>(3)?,
            "company_id": opt(r.get::<_, i64>(4)?), "rule": r.get::<_, String>(5)?, "item": r.get::<_, Option<String>>(6)?, "severity": r.get::<_, String>(7)?,
            "title": r.get::<_, String>(8)?, "body": r.get::<_, String>(9)?, "since": r.get::<_, i64>(10)?,
            "closed_at": r.get::<_, Option<i64>>(11)?, "closed_reason": r.get::<_, Option<String>>(12)?,
        }))
    };
    let rows: Vec<Value> = if open {
        st2.query_map(params![u.scope()], map)?.collect::<rusqlite::Result<_>>()?
    } else {
        st2.query_map(params![u.scope(), since], map)?.collect::<rusqlite::Result<_>>()?
    };
    Ok(Json(Value::Array(rows)))
}

pub async fn alert_close(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let row: Option<(i64, i64, String, Option<String>, i64)> = conn
        .query_row("SELECT device_id,company_id,rule,item,open FROM alerts WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
        .optional()?;
    let (did, cid, rule, item, open) = row.ok_or_else(ApiError::not_found)?;
    if !u.can_company(cid) {
        return Err(ApiError::not_found());
    }
    if open == 1 {
        let t = now();
        conn.execute("UPDATE alerts SET open=0,closed_at=?1,closed_reason=?2 WHERE id=?3", params![t, format!("{} 標為已處理", u.display_name), id])?;
        conn.execute("INSERT OR IGNORE INTO alert_suppress(device_id,rule,item) VALUES(?1,?2,?3)", params![did, rule, item.unwrap_or_default()])?;
    }
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub struct ScopeQ {
    #[serde(default)]
    scope: Option<String>,
}

fn rules_scope(u: &User, snap: &Snap, scope: Option<&str>) -> ApiResult<(String, Option<i64>, bool)> {
    let scope = scope.map(|s| s.to_string()).unwrap_or_else(|| match u.company_id {
        Some(c) if !u.is_platform() => format!("company:{c}"),
        _ => "all".into(),
    });
    if scope == "all" {
        return Ok((scope, None, u.is_platform()));
    }
    let cid = scope.strip_prefix("company:").and_then(|x| x.parse::<i64>().ok()).ok_or_else(|| ApiError::bad("scope 必須是 all 或 company:<id>"))?;
    company_access(snap, u, cid)?;
    Ok((format!("company:{cid}"), Some(cid), true))
}

fn rules_json(snap: &Snap, scope: &str, cid: Option<i64>, editable: bool) -> Value {
    let eff = snap.eff_rules(cid);
    let layer = snap.rule_layers.get(scope);
    let rules: Vec<Value> = settings::RULES
        .iter()
        .map(|d| {
            let r = settings::rule_of(&eff, d.key);
            let source = if cid.is_some() && layer.map(|l| l.contains_key(d.key)).unwrap_or(false) { "company" } else { "all" };
            json!({
                "key": d.key, "on": r.on, "severity": d.severity, "threshold": r.threshold, "options": d.options, "unit": d.unit,
                "label": d.label, "note": d.note, "source": source,
            })
        })
        .collect();
    json!({ "scope": scope, "editable": editable, "rules": rules })
}

pub async fn rules_get(State(st): State<St>, Admin(u): Admin, Query(q): Query<ScopeQ>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let (scope, cid, editable) = rules_scope(&u, &snap, q.scope.as_deref())?;
    Ok(Json(rules_json(&snap, &scope, cid, editable)))
}

#[derive(Deserialize)]
pub struct RulesIn {
    rules: Value,
}

pub async fn rules_put(State(st): State<St>, Admin(u): Admin, Query(q): Query<ScopeQ>, J(b): J<RulesIn>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let (scope, cid, editable) = rules_scope(&u, &snap, q.scope.as_deref())?;
    if !editable {
        return Err(ApiError::forbidden());
    }
    let upd = settings::validate_rules(&b.rules).map_err(ApiError::bad)?;
    let mut layer = snap.rule_layers.get(&scope).cloned().unwrap_or_default();
    let parent = snap.eff_rules(None);
    for (k, v) in upd {
        if cid.is_some() && parent.get(&k) == Some(&v) {
            layer.remove(&k);
        } else {
            layer.insert(k, v);
        }
    }
    conn.execute(
        "INSERT INTO alert_rule_layers(scope,data) VALUES(?1,?2) ON CONFLICT(scope) DO UPDATE SET data=excluded.data",
        params![scope, Value::Object(layer).to_string()],
    )?;
    let actor = u.actor();
    add_event(&conn, now(), "setting", "告警規則變更", &format!("{actor} 修改「{}」的告警規則", scope_name(&snap, &conn, &scope)), None, cid, Some(&actor))?;
    logic::evaluate_all(&conn, st.cfg.display_offset_min)?;
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    Ok(Json(rules_json(&snap, &scope, cid, editable)))
}

// ------------------------------------------------------------------ uploads

#[derive(Deserialize)]
pub struct RangeQ {
    #[serde(default)]
    range: Option<String>,
}

pub async fn uploads(State(st): State<St>, Admin(u): Admin, Query(q): Query<RangeQ>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let hourly = q.range.as_deref() != Some("14d");
    let (step, n) = if hourly { (3600, 24) } else { (86400, 14) };
    let last_start = if hourly { hour_start(snap.now, snap.disp_off) } else { day_start(snap.now, snap.disp_off) };
    let first = last_start - (n - 1) * step;
    let mut buckets: Vec<Map<String, Value>> = Vec::new();
    let visible: Vec<i64> = {
        let mut v: Vec<i64> = snap.companies.keys().copied().filter(|c| u.can_company(*c)).collect();
        v.sort();
        v
    };
    let mut sums: HashMap<(i64, i64), i64> = HashMap::new();
    {
        let mut qq = conn.prepare("SELECT company_id,completed_at,size FROM uploads WHERE status='complete' AND completed_at>=?1 AND (?2 IS NULL OR company_id=?2)")?;
        let rows = qq.query_map(params![first, u.scope()], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
        for row in rows {
            let (c, t, sz) = row?;
            let idx = (t - first).div_euclid(step);
            if (0..n).contains(&idx) {
                *sums.entry((c, idx)).or_default() += sz;
            }
        }
    }
    for i in 0..n {
        let mut by = Map::new();
        for c in &visible {
            by.insert(c.to_string(), json!(sums.get(&(*c, i)).copied().unwrap_or(0)));
        }
        let mut b = Map::new();
        b.insert("start".into(), json!(first + i * step));
        b.insert("end".into(), json!(first + (i + 1) * step));
        b.insert("by_company".into(), Value::Object(by));
        buckets.push(b);
    }
    let ups = logic::upload_stats(&conn, &snap)?;
    let devs = attached_devices(&conn, &u)?;
    let devices: Vec<Value> = devs
        .iter()
        .map(|d| {
            let s = snap.eff_settings(d.company_id, d.id);
            let stt = logic::device_state(&snap, d, &s);
            let up = ups.get(&d.id).copied().unwrap_or_default();
            let next = if stt.state == "online" { logic::next_upload_at(&s, snap.offset_of(d.company_id), snap.now) } else { None };
            json!({
                "id": d.id, "label": d.label, "user_name": d.user_name, "company_id": d.company_id,
                "settings": { "upInterval": s.get("upInterval"), "upWindow": s.get("upWindow"), "bandwidth": s.get("bandwidth") },
                "state": stt.state, "off_reason": stt.off_reason, "last_upload_at": up.last_at, "next_upload_at": next,
                "today_bytes": up.today, "backlog_mb": d.backlog_mb, "avg7_bytes": up.avg7,
            })
        })
        .collect();
    let stored: i64 = conn.query_row("SELECT COALESCE(SUM(size),0) FROM uploads WHERE status='complete' AND (?1 IS NULL OR company_id=?1)", [u.scope()], |r| r.get(0))?;
    let disk = if u.is_platform() {
        storage::disk_json(&conn, st.disk(), stored)?
    } else {
        json!({ "total_bytes": null, "free_bytes": null, "uploads_bytes": stored })
    };
    Ok(Json(json!({ "now": snap.now, "range": if hourly { "24h" } else { "14d" }, "buckets": buckets, "devices": devices, "disk": disk })))
}

// ------------------------------------------------------------------ settings

fn settings_json(conn: &Connection, snap: &Snap, u: &User) -> ApiResult<Value> {
    let mut layers = Map::new();
    let mut versions = Map::new();
    layers.insert("all".into(), Value::Object(snap.all_layer()));
    versions.insert("all".into(), json!(snap.layers.get("all").map(|x| x.1).unwrap_or(0)));
    let mut cs: Vec<&Company> = snap.companies.values().filter(|c| u.can_company(c.id)).collect();
    cs.sort_by_key(|c| c.id);
    for c in &cs {
        let k = format!("company:{}", c.id);
        layers.insert(k.clone(), Value::Object(snap.layer(&k).cloned().unwrap_or_default()));
        versions.insert(k.clone(), json!(snap.layers.get(&k).map(|x| x.1).unwrap_or(0)));
    }
    let devs = attached_devices(conn, u)?;
    let mut devices = Vec::new();
    for d in &devs {
        let k = format!("device:{}", d.id);
        layers.insert(k.clone(), Value::Object(snap.layer(&k).cloned().unwrap_or_default()));
        versions.insert(k.clone(), json!(snap.layers.get(&k).map(|x| x.1).unwrap_or(0)));
        let s = snap.eff_settings(d.company_id, d.id);
        let stt = logic::device_state(snap, d, &s);
        devices.push(json!({ "id": d.id, "label": d.label, "user_name": d.user_name, "company_id": d.company_id, "state": stt.state }));
    }
    Ok(json!({
        "now": snap.now,
        "editable_all": u.is_platform(),
        "layers": layers,
        "versions": versions,
        "companies": cs.iter().map(|c| json!({ "id": c.id, "name": c.name, "short": c.short(), "utc_offset_min": c.offset })).collect::<Vec<_>>(),
        "devices": devices,
    }))
}

pub async fn settings_get(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    Ok(Json(settings_json(&conn, &snap, &u)?))
}

#[derive(Deserialize)]
pub struct SaveIn {
    layers: Map<String, Value>,
}

pub async fn settings_save(State(st): State<St>, Admin(u): Admin, J(b): J<SaveIn>) -> ApiResult<Json<Value>> {
    let mut conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    // classify and authorize first; nothing is written unless everything is valid
    let mut all_new: Option<Map<String, Value>> = None;
    let mut comp_new: Vec<(i64, Map<String, Value>)> = Vec::new();
    let mut dev_new: Vec<(Dev, Map<String, Value>)> = Vec::new();
    for (scope, v) in &b.layers {
        let layer = settings::validate_layer(v).map_err(ApiError::bad)?;
        if scope == "all" {
            platform_only(&u)?;
            all_new = Some(settings::merged(&snap.all_layer(), Some(&layer)));
        } else if let Some(c) = scope.strip_prefix("company:").and_then(|x| x.parse::<i64>().ok()) {
            company_access(&snap, &u, c)?;
            comp_new.push((c, layer));
        } else if let Some(d) = scope.strip_prefix("device:").and_then(|x| x.parse::<i64>().ok()) {
            let dev = dev_access(&conn, &u, d)?;
            if dev.detached_at.is_some() {
                return Err(ApiError::not_found());
            }
            dev_new.push((dev, layer));
        } else {
            return Err(ApiError::bad(format!("不認得的範圍：{scope}")));
        }
    }
    let all_eff = all_new.clone().unwrap_or_else(|| snap.all_layer());
    let comp_eff = |cid: i64, comp_new: &Vec<(i64, Map<String, Value>)>| -> Map<String, Value> {
        let layer = comp_new.iter().find(|(c, _)| *c == cid).map(|(_, l)| l.clone()).or_else(|| snap.layer(&format!("company:{cid}")).cloned());
        settings::merged(&all_eff, layer.as_ref())
    };
    let mut writes: Vec<(String, Map<String, Value>, Option<i64>, Option<i64>)> = Vec::new(); // scope, layer, company, device
    if let Some(a) = &all_new {
        writes.push(("all".into(), a.clone(), None, None));
    }
    for (c, l) in &comp_new {
        let mut l = l.clone();
        settings::strip_equal(&mut l, &all_eff);
        writes.push((format!("company:{c}"), l, Some(*c), None));
    }
    for (d, l) in &dev_new {
        let mut l = l.clone();
        settings::strip_equal(&mut l, &comp_eff(d.company_id, &comp_new));
        writes.push((format!("device:{}", d.id), l, Some(d.company_id), Some(d.id)));
    }
    let actor = u.actor();
    let t = now();
    let tx = conn.transaction()?;
    for (scope, layer, cid, did) in writes {
        let old = if scope == "all" { snap.all_layer() } else { snap.layer(&scope).cloned().unwrap_or_default() };
        let diff = settings::diff_text(&old, &layer);
        if diff.is_empty() {
            continue;
        }
        let ver = next_counter(&tx, "settings_version")?;
        tx.execute(
            "INSERT INTO settings_layers(scope,data,version) VALUES(?1,?2,?3) ON CONFLICT(scope) DO UPDATE SET data=excluded.data, version=excluded.version",
            params![scope, Value::Object(layer).to_string(), ver],
        )?;
        let name = scope_name(&snap, &tx, &scope);
        add_event(&tx, t, "setting", "設定變更", &format!("{actor} 修改「{name}」：{}", diff.join("、")), did, cid, Some(&actor))?;
    }
    tx.commit()?;
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    Ok(Json(settings_json(&conn, &snap, &u)?))
}

// ------------------------------------------------------------------ events

fn query_events(conn: &Connection, u: &User, kind: Option<&str>, device: Option<i64>, limit: i64, before: Option<i64>, since: Option<i64>) -> ApiResult<Vec<Value>> {
    let mut q = conn.prepare(
        "SELECT e.id,e.at,e.type,e.title,e.text,e.device_id,d.label,e.company_id,e.actor FROM events e LEFT JOIN devices d ON d.id=e.device_id
         WHERE (?1 IS NULL OR e.company_id=?1) AND (?2 IS NULL OR e.type=?2) AND (?3 IS NULL OR e.device_id=?3)
           AND (?4 IS NULL OR e.id<?4) AND (?5 IS NULL OR e.at>=?5)
         ORDER BY e.at DESC, e.id DESC LIMIT ?6",
    )?;
    let rows = q.query_map(params![u.scope(), kind, device, before, since, limit.clamp(1, 500)], |r| {
        Ok(json!({
            "id": r.get::<_, i64>(0)?, "at": r.get::<_, i64>(1)?, "type": r.get::<_, String>(2)?, "title": r.get::<_, String>(3)?,
            "text": r.get::<_, String>(4)?, "device_id": r.get::<_, Option<i64>>(5)?, "device_label": r.get::<_, Option<String>>(6)?,
            "company_id": r.get::<_, Option<i64>>(7)?, "actor": r.get::<_, Option<String>>(8)?,
        }))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

#[derive(Deserialize)]
pub struct EventsQ {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    device_id: Option<i64>,
    #[serde(default)]
    limit: Option<i64>,
    #[serde(default)]
    before_id: Option<i64>,
}

pub async fn events(State(st): State<St>, Admin(u): Admin, Query(q): Query<EventsQ>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let kind = q.kind.as_deref().filter(|k| !k.is_empty() && *k != "all");
    if let Some(d) = q.device_id {
        dev_access(&conn, &u, d)?;
    }
    Ok(Json(Value::Array(query_events(&conn, &u, kind, q.device_id, q.limit.unwrap_or(200), q.before_id, None)?)))
}

// ------------------------------------------------------------------ companies & admins

fn company_json(conn: &Connection, snap: &Snap, c: &Company) -> ApiResult<Value> {
    let admins: Vec<Value> = {
        let mut q = conn.prepare("SELECT id,username,display_name,active,password_hash IS NULL FROM users WHERE company_id=?1 ORDER BY id")?;
        let rows = q.query_map([c.id], |r| {
            Ok(json!({ "id": r.get::<_, i64>(0)?, "username": r.get::<_, String>(1)?, "display_name": r.get::<_, String>(2)?,
                       "active": r.get::<_, i64>(3)? != 0, "pending_setup": r.get::<_, bool>(4)? }))
        })?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut counts = HashMap::new();
    {
        let mut q = conn.prepare("SELECT status,COUNT(*) FROM access_keys WHERE company_id=?1 GROUP BY status")?;
        let rows = q.query_map([c.id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (s, n) = row?;
            counts.insert(s, n);
        }
    }
    let devs = logic::load_devices(conn, "d.detached_at IS NULL AND d.company_id=?1", &[&c.id as &dyn ToSql])?;
    let online = devs.iter().filter(|d| logic::device_state(snap, d, &snap.eff_settings(d.company_id, d.id)).state == "online").count();
    Ok(json!({
        "id": c.id, "name": c.name, "short": c.short(), "region": c.region, "utc_offset_min": c.offset, "prefix": c.prefix,
        "active": c.active, "created_at": c.created_at, "contact_name": c.contact_name, "contact_email": c.contact_email,
        "admins": admins,
        "key_counts": { "bound": counts.get("bound").copied().unwrap_or(0), "unused": counts.get("unused").copied().unwrap_or(0), "revoked": counts.get("revoked").copied().unwrap_or(0) },
        "devices_online": online, "devices_total": devs.len(),
    }))
}

pub async fn companies(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let mut cs: Vec<&Company> = snap.companies.values().filter(|c| u.can_company(c.id)).collect();
    cs.sort_by_key(|c| c.id);
    let mut out = Vec::new();
    for c in cs {
        out.push(company_json(&conn, &snap, c)?);
    }
    Ok(Json(Value::Array(out)))
}

fn create_admin_user(conn: &Connection, st: &St, username: &str, display_name: &str, company_id: i64) -> ApiResult<(i64, String)> {
    let uname = username.trim().to_lowercase();
    if !valid_username(&uname) {
        return Err(ApiError::bad("登入帳號只能用英數字和 . _ -，1–32 個字"));
    }
    let exists: Option<i64> = conn.query_row("SELECT id FROM users WHERE username=?1", [&uname], |r| r.get(0)).optional()?;
    if exists.is_some() {
        return Err(ApiError::conflict("username_taken", "這個登入帳號已經有人用了"));
    }
    let token = random_token(24);
    conn.execute(
        "INSERT INTO users(username,display_name,role,company_id,setup_token_hash,setup_expires,created_at) VALUES(?1,?2,'company',?3,?4,?5,?6)",
        params![uname, display_name, company_id, sha256_hex(token.as_bytes()), now() + 7 * 86400, now()],
    )?;
    Ok((conn.last_insert_rowid(), st.cfg.setup_link(&token)))
}

#[derive(Deserialize)]
pub struct CompanyIn {
    name: String,
    region: String,
    #[serde(default)]
    prefix: Option<String>,
    #[serde(default)]
    contact_name: Option<String>,
    #[serde(default)]
    contact_email: Option<String>,
    admin_username: String,
    admin_display_name: String,
}

pub async fn company_create(State(st): State<St>, Admin(u): Admin, J(b): J<CompanyIn>) -> ApiResult<Json<Value>> {
    platform_only(&u)?;
    let name = text(&b.name, 40, "公司名稱", true)?;
    let offset = logic::region_offset(&b.region).ok_or_else(|| ApiError::bad("國家／地區必須是 TW 或 JP"))?;
    let prefix = b.prefix.as_deref().map(|p| p.trim().to_uppercase()).filter(|p| !p.is_empty()).unwrap_or_else(|| b.region.clone());
    if prefix.is_empty() || prefix.len() > 6 || !prefix.bytes().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit()) {
        return Err(ApiError::bad("電腦編號前綴只能用大寫英文和數字，最多 6 個字"));
    }
    let contact_name = text(b.contact_name.as_deref().unwrap_or(""), 40, "聯絡人", false)?;
    let contact_email = text(b.contact_email.as_deref().unwrap_or(""), 120, "聯絡 Email", false)?;
    let admin_display = text(&b.admin_display_name, 40, "管理員姓名", true)?;
    let mut conn = st.db.lock();
    let tx = conn.transaction()?;
    let t = now();
    tx.execute(
        "INSERT INTO companies(name,region,prefix,utc_offset_min,contact_name,contact_email,created_at) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![name, b.region, prefix, offset, if contact_name.is_empty() { admin_display.clone() } else { contact_name }, contact_email, t],
    )?;
    let cid = tx.last_insert_rowid();
    let (aid, link) = create_admin_user(&tx, &st, &b.admin_username, &admin_display, cid)?;
    let actor = u.actor();
    let short = format!("{name}（{}）", logic::region_name(&b.region));
    add_event(&tx, t, "setting", "新增公司帳號", &format!("{actor} 新增公司「{short}」，管理員 {admin_display}"), None, Some(cid), Some(&actor))?;
    tx.commit()?;
    let snap = snap(&st, &conn)?;
    let c = snap.companies.get(&cid).cloned().ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({
        "company": company_json(&conn, &snap, &c)?,
        "admin": { "id": aid, "username": b.admin_username.trim().to_lowercase() },
        "setup_link": link,
    })))
}

#[derive(Deserialize)]
pub struct CompanyPatch {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    contact_name: Option<String>,
    #[serde(default)]
    contact_email: Option<String>,
    #[serde(default)]
    active: Option<bool>,
}

pub async fn company_patch(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, J(b): J<CompanyPatch>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let c = company_access(&snap, &u, id)?;
    platform_only(&u)?;
    let actor = u.actor();
    let t = now();
    let name = b.name.as_deref().map(|n| text(n, 40, "公司名稱", true)).transpose()?;
    let cname = b.contact_name.as_deref().map(|n| text(n, 40, "聯絡人", false)).transpose()?;
    let cmail = b.contact_email.as_deref().map(|n| text(n, 120, "聯絡 Email", false)).transpose()?;
    if let Some(n) = &name {
        conn.execute("UPDATE companies SET name=?1 WHERE id=?2", params![n, id])?;
    }
    if let Some(n) = &cname {
        conn.execute("UPDATE companies SET contact_name=?1 WHERE id=?2", params![n, id])?;
    }
    if let Some(n) = &cmail {
        conn.execute("UPDATE companies SET contact_email=?1 WHERE id=?2", params![n, id])?;
    }
    if let Some(a) = b.active {
        if a != c.active {
            conn.execute("UPDATE companies SET active=?1 WHERE id=?2", params![a as i64, id])?;
            if !a {
                conn.execute("DELETE FROM sessions WHERE user_id IN (SELECT id FROM users WHERE company_id=?1)", [id])?;
            }
            let what = if a { "重新啟用公司帳號" } else { "停用公司帳號" };
            add_event(&conn, t, "setting", what, &format!("{actor} {what}「{}」", c.short()), None, Some(id), Some(&actor))?;
        }
    }
    if b.name.is_some() || b.contact_name.is_some() || b.contact_email.is_some() {
        add_event(&conn, t, "setting", "修改公司資料", &format!("{actor} 修改「{}」的公司資料", c.short()), None, Some(id), Some(&actor))?;
    }
    logic::evaluate_all(&conn, st.cfg.display_offset_min)?;
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    let c = snap.companies.get(&id).cloned().ok_or_else(ApiError::not_found)?;
    Ok(Json(company_json(&conn, &snap, &c)?))
}

#[derive(Deserialize)]
pub struct AdminIn {
    username: String,
    display_name: String,
}

pub async fn company_admin_create(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, J(b): J<AdminIn>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let c = company_access(&snap, &u, id)?;
    platform_only(&u)?;
    let display = text(&b.display_name, 40, "管理員姓名", true)?;
    let (aid, link) = create_admin_user(&conn, &st, &b.username, &display, id)?;
    let actor = u.actor();
    add_event(&conn, now(), "setting", "新增管理員", &format!("{actor} 為「{}」新增管理員 {display}", c.short()), None, Some(id), Some(&actor))?;
    Ok(Json(json!({ "admin": { "id": aid, "username": b.username.trim().to_lowercase(), "display_name": display }, "setup_link": link })))
}

pub async fn admin_reset(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    platform_only(&u)?;
    if id == u.id {
        return Err(ApiError::bad("不能重設自己的密碼；請用「修改密碼」"));
    }
    let conn = st.db.lock();
    let row: Option<(String, Option<i64>)> = conn.query_row("SELECT display_name,company_id FROM users WHERE id=?1", [id], |r| Ok((r.get(0)?, r.get(1)?))).optional()?;
    let (name, cid) = row.ok_or_else(ApiError::not_found)?;
    let token = random_token(24);
    conn.execute(
        "UPDATE users SET password_hash=NULL, must_change_password=0, setup_token_hash=?1, setup_expires=?2 WHERE id=?3",
        params![sha256_hex(token.as_bytes()), now() + 7 * 86400, id],
    )?;
    conn.execute("DELETE FROM sessions WHERE user_id=?1", [id])?;
    let actor = u.actor();
    add_event(&conn, now(), "setting", "重設管理員密碼", &format!("{actor} 重設 {name} 的密碼（產生新的設定連結）"), None, cid, Some(&actor))?;
    Ok(Json(json!({ "setup_link": st.cfg.setup_link(&token) })))
}

// ------------------------------------------------------------------ keys

struct KeyRow {
    id: i64,
    company_id: i64,
    user_name: String,
    dept: String,
    tail: String,
    status: String,
    device_id: Option<i64>,
    note: String,
    created_at: i64,
    created_by: String,
}

const KEY_COLS: &str = "id,company_id,user_name,dept,tail,status,device_id,note,created_at,created_by";

fn key_row(r: &rusqlite::Row) -> rusqlite::Result<KeyRow> {
    Ok(KeyRow {
        id: r.get(0)?,
        company_id: r.get(1)?,
        user_name: r.get(2)?,
        dept: r.get(3)?,
        tail: r.get(4)?,
        status: r.get(5)?,
        device_id: r.get(6)?,
        note: r.get(7)?,
        created_at: r.get(8)?,
        created_by: r.get(9)?,
    })
}

fn load_key(conn: &Connection, id: i64) -> rusqlite::Result<Option<KeyRow>> {
    conn.query_row(&format!("SELECT {KEY_COLS} FROM access_keys WHERE id=?1"), [id], key_row).optional()
}

fn key_json(conn: &Connection, snap: &Snap, k: &KeyRow) -> ApiResult<Value> {
    let dev = match k.device_id {
        Some(d) => logic::load_device(conn, d)?.filter(|x| x.detached_at.is_none()),
        None => None,
    };
    let device = dev.map(|d| {
        let s = snap.eff_settings(d.company_id, d.id);
        let stt = logic::device_state(snap, &d, &s);
        json!({ "id": d.id, "label": d.label, "hostname": d.hostname, "os_family": d.os_family, "state": stt.state, "activity": stt.activity,
                "off_reason": stt.off_reason, "state_since": stt.since, "last_heartbeat_at": d.last_hb_at, "paused": d.paused.unwrap_or(false) })
    });
    Ok(json!({
        "id": k.id, "company_id": k.company_id, "user_name": k.user_name, "dept": k.dept, "tail": k.tail, "status": k.status,
        "created_at": k.created_at, "created_by": k.created_by, "note": k.note, "device": device,
    }))
}

pub async fn keys(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    company_access(&snap, &u, id)?;
    let list: Vec<KeyRow> = {
        let mut q = conn.prepare(&format!(
            "SELECT {KEY_COLS} FROM access_keys WHERE company_id=?1 ORDER BY CASE status WHEN 'bound' THEN 0 WHEN 'unused' THEN 1 ELSE 2 END, id"
        ))?;
        let rows = q.query_map([id], key_row)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let mut out = Vec::new();
    for k in &list {
        out.push(key_json(&conn, &snap, k)?);
    }
    Ok(Json(Value::Array(out)))
}

fn new_key_value(conn: &Connection) -> ApiResult<(String, String, String)> {
    for _ in 0..10 {
        let k = generate_key();
        let h = key_hash(&k);
        let taken: Option<i64> = conn.query_row("SELECT id FROM access_keys WHERE key_hash=?1", [&h], |r| r.get(0)).optional()?;
        if taken.is_none() {
            let tail = k[12..].to_string();
            return Ok((format_key(&k), h, tail));
        }
    }
    Err(ApiError::internal("could not generate a unique key"))
}

#[derive(Deserialize)]
pub struct KeyIn {
    user_name: String,
    #[serde(default)]
    dept: Option<String>,
}

pub async fn key_create(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, J(b): J<KeyIn>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let c = company_access(&snap, &u, id)?;
    let name = text(&b.user_name, 40, "姓名", true)?;
    let dept = text(b.dept.as_deref().unwrap_or(""), 40, "部門", false)?;
    let (formatted, h, tail) = new_key_value(&conn)?;
    let actor = u.actor();
    let t = now();
    conn.execute(
        "INSERT INTO access_keys(company_id,user_name,dept,key_hash,tail,status,created_at,created_by) VALUES(?1,?2,?3,?4,?5,'unused',?6,?7)",
        params![c.id, name, dept, h, tail, t, actor],
    )?;
    let kid = conn.last_insert_rowid();
    add_event(&conn, t, "key", "新增金鑰", &format!("{actor} 新增使用者 {name}，金鑰 ••••{tail}"), None, Some(c.id), Some(&actor))?;
    let k = load_key(&conn, kid)?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "key": key_json(&conn, &snap, &k)?, "connection_code": st.cfg.connection_code(&formatted, &st.tls.fp_b32) })))
}

#[derive(Deserialize)]
pub struct KeyPatch {
    #[serde(default)]
    user_name: Option<String>,
    #[serde(default)]
    dept: Option<String>,
    #[serde(default)]
    note: Option<String>,
}

pub async fn key_patch(State(st): State<St>, Admin(u): Admin, Path(id): Path<i64>, J(b): J<KeyPatch>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let k = load_key(&conn, id)?.ok_or_else(ApiError::not_found)?;
    company_access(&snap, &u, k.company_id)?;
    let name = b.user_name.as_deref().map(|n| text(n, 40, "姓名", true)).transpose()?;
    let dept = b.dept.as_deref().map(|n| text(n, 40, "部門", false)).transpose()?;
    let note = b.note.as_deref().map(|n| text(n, 120, "備註", false)).transpose()?;
    if let Some(n) = &name {
        conn.execute("UPDATE access_keys SET user_name=?1 WHERE id=?2", params![n, id])?;
    }
    if let Some(n) = &dept {
        conn.execute("UPDATE access_keys SET dept=?1 WHERE id=?2", params![n, id])?;
    }
    if let Some(n) = &note {
        conn.execute("UPDATE access_keys SET note=?1 WHERE id=?2", params![n, id])?;
    }
    let k = load_key(&conn, id)?.ok_or_else(ApiError::not_found)?;
    Ok(Json(json!({ "key": key_json(&conn, &snap, &k)? })))
}

pub async fn key_action(State(st): State<St>, Admin(u): Admin, Path((id, action)): Path<(i64, String)>) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let snap = snap(&st, &conn)?;
    let k = load_key(&conn, id)?.ok_or_else(ApiError::not_found)?;
    company_access(&snap, &u, k.company_id)?;
    let actor = u.actor();
    let t = now();
    let who = format!("{} 的金鑰 ••••{}", k.user_name, k.tail);
    let mut extra: Option<String> = None;
    match action.as_str() {
        "revoke" => {
            if k.status != "revoked" {
                conn.execute("UPDATE access_keys SET status='revoked' WHERE id=?1", [id])?;
                add_event(&conn, t, "key", "停用金鑰", &format!("{actor} 停用 {who}"), k.device_id, Some(k.company_id), Some(&actor))?;
            }
        }
        "enable" => {
            if k.status != "revoked" {
                return Err(ApiError::conflict("not_revoked", "這把金鑰沒有被停用"));
            }
            let attached = match k.device_id {
                Some(d) => logic::load_device(&conn, d)?.map(|x| x.detached_at.is_none()).unwrap_or(false),
                None => false,
            };
            let status = if attached { "bound" } else { "unused" };
            if !attached {
                conn.execute("UPDATE access_keys SET device_id=NULL WHERE id=?1", [id])?;
            }
            conn.execute("UPDATE access_keys SET status=?1 WHERE id=?2", params![status, id])?;
            add_event(&conn, t, "key", "重新啟用金鑰", &format!("{actor} 重新啟用 {who}"), k.device_id, Some(k.company_id), Some(&actor))?;
        }
        "unbind" => {
            let d = k.device_id.ok_or_else(|| ApiError::conflict("not_bound", "這把金鑰沒有綁定電腦"))?;
            let label: String = conn.query_row("SELECT label FROM devices WHERE id=?1", [d], |r| r.get(0))?;
            conn.execute("UPDATE devices SET detached_at=?1 WHERE id=?2 AND detached_at IS NULL", params![t, d])?;
            let status = if k.status == "revoked" { "revoked" } else { "unused" };
            conn.execute("UPDATE access_keys SET status=?1, device_id=NULL WHERE id=?2", params![status, id])?;
            add_event(&conn, t, "key", "解綁電腦", &format!("{actor} 解綁 {who} 與 {label}"), Some(d), Some(k.company_id), Some(&actor))?;
        }
        "regenerate" => {
            if k.status != "unused" {
                return Err(ApiError::conflict("not_unused", "只有「未使用」的金鑰可以重新產生連線碼；已綁定的請先解綁"));
            }
            let (formatted, h, tail) = new_key_value(&conn)?;
            conn.execute("UPDATE access_keys SET key_hash=?1, tail=?2 WHERE id=?3", params![h, tail, id])?;
            add_event(&conn, t, "key", "重新產生連線碼", &format!("{actor} 重新產生 {} 的連線碼（舊的 ••••{} 失效，新的 ••••{tail}）", k.user_name, k.tail), None, Some(k.company_id), Some(&actor))?;
            extra = Some(st.cfg.connection_code(&formatted, &st.tls.fp_b32));
        }
        _ => return Err(ApiError::not_found()),
    }
    logic::evaluate_all(&conn, st.cfg.display_offset_min)?;
    let snap = Snap::load(&conn, st.cfg.display_offset_min)?;
    let k = load_key(&conn, id)?.ok_or_else(ApiError::not_found)?;
    let mut out = json!({ "key": key_json(&conn, &snap, &k)? });
    if let Some(code) = extra {
        out["connection_code"] = json!(code);
    }
    Ok(Json(out))
}

// ------------------------------------------------------------------ server info

pub async fn server_info(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    let conn = st.db.lock();
    let devices_total: i64 = conn.query_row("SELECT COUNT(*) FROM devices WHERE detached_at IS NULL AND (?1 IS NULL OR company_id=?1)", [u.scope()], |r| r.get(0))?;
    let (disk, retention) = if u.is_platform() {
        let stored: i64 = conn.query_row("SELECT COALESCE(SUM(size),0) FROM uploads WHERE status='complete'", [], |r| r.get(0))?;
        (storage::disk_json(&conn, st.disk(), stored)?, storage::retention_json(&conn, now(), st.cfg.display_offset_min)?)
    } else {
        (Value::Null, Value::Null)
    };
    let _ = meta_get(&conn, "schema_version")?;
    Ok(Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "public_ip": st.cfg.public_ip.map(|i| i.to_string()),
        "public_port": st.cfg.public_port,
        "admin_url": st.cfg.admin_url(),
        "fingerprint_b32": st.tls.fp_b32,
        "fingerprint_hex": st.tls.fp_hex,
        "cert_not_after": st.tls.not_after,
        "connection_prefix": st.cfg.connection_prefix(),
        "started_at": st.started_at,
        "devices_total": devices_total,
        "disk": disk,
        "retention": retention,
        "test_hooks": u.is_platform() && st.cfg.test_hooks,
    })))
}

#[derive(Deserialize)]
pub struct RetentionIn {
    days: i64,
}

/// PUT /api/admin/server/retention (platform): how many days uploaded packages are kept (0 = forever).
pub async fn retention_put(State(st): State<St>, Admin(u): Admin, J(b): J<RetentionIn>) -> ApiResult<Json<Value>> {
    platform_only(&u)?;
    let conn = st.db.lock();
    storage::set_retention(&conn, b.days, &u.actor())?;
    Ok(Json(storage::retention_json(&conn, now(), st.cfg.display_offset_min)?))
}

// ------------------------------------------------------------------ test hooks (FDE_TEST_HOOKS=1 only)

fn test_only(st: &St, u: &User) -> ApiResult<()> {
    if !st.cfg.test_hooks {
        return Err(ApiError::not_found());
    }
    platform_only(u)
}

/// POST /api/admin/test/cleanup: run the daily retention cleanup now.
pub async fn test_cleanup(State(st): State<St>, Admin(u): Admin) -> ApiResult<Json<Value>> {
    test_only(&st, &u)?;
    let s2 = st.clone();
    let r = tokio::task::spawn_blocking(move || storage::run_cleanup(&s2.db, &s2.cfg.data_dir, s2.cfg.display_offset_min)).await?.map_err(ApiError::internal)?;
    Ok(Json(r.json()))
}

#[derive(Deserialize)]
pub struct TestDiskIn {
    #[serde(default)]
    total_bytes: Option<u64>,
    #[serde(default)]
    free_bytes: Option<u64>,
}

/// POST /api/admin/test/disk {total_bytes?, free_bytes?}: fake the disk numbers (both null = real values again),
/// then evaluate the disk alert at once.
pub async fn test_disk(State(st): State<St>, Admin(u): Admin, J(b): J<TestDiskIn>) -> ApiResult<Json<Value>> {
    test_only(&st, &u)?;
    {
        let mut g = st.disk_override.lock().unwrap_or_else(|p| p.into_inner());
        *g = if b.total_bytes.is_none() && b.free_bytes.is_none() { None } else { Some((b.total_bytes, b.free_bytes)) };
    }
    let conn = st.db.lock();
    storage::evaluate_disk(&conn, st.disk(), st.cfg.display_offset_min)?;
    let stored: i64 = conn.query_row("SELECT COALESCE(SUM(size),0) FROM uploads WHERE status='complete'", [], |r| r.get(0))?;
    Ok(Json(storage::disk_json(&conn, st.disk(), stored)?))
}
