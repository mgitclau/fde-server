//! App state, router, auth extractors, rate limiting, background loop, TLS serving.
use crate::config::Config;
use crate::db::{self, Db};
use crate::tls::TlsInfo;
use crate::util::*;
use crate::{admin, device_api, logic, storage, web};
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, patch, post, put};
use axum::Router;
use rusqlite::{params, OptionalExtension};
use serde::de::DeserializeOwned;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct AppState {
    pub db: Db,
    pub cfg: Config,
    pub tls: TlsInfo,
    pub limiter: RateLimiter,
    pub busy_uploads: Mutex<HashSet<String>>,
    pub bundle_slots: tokio::sync::Semaphore,
    pub started_at: i64,
    /// Test hooks only: fake (total, free) bytes; None in each slot = the real value.
    pub disk_override: Mutex<Option<(Option<u64>, Option<u64>)>>,
}

pub type St = Arc<AppState>;

impl AppState {
    /// Size and free space of the disk holding data_dir (with the test override applied).
    pub fn disk(&self) -> Option<storage::Disk> {
        let real = device_api::disk_space(&self.cfg.data_dir);
        let ov = *self.disk_override.lock().unwrap_or_else(|p| p.into_inner());
        match ov {
            Some((t, f)) => {
                let (rt, rf) = real.unwrap_or((0, 0));
                let total = t.unwrap_or(rt);
                Some(storage::Disk { total, free: f.unwrap_or(rf).min(total) })
            }
            None => real.map(|(total, free)| storage::Disk { total, free }),
        }
    }
}

// ------------------------------------------------------------------ rate limiting

#[derive(Default)]
pub struct RateLimiter {
    m: Mutex<HashMap<String, VecDeque<i64>>>,
}

impl RateLimiter {
    fn with<R>(&self, f: impl FnOnce(&mut HashMap<String, VecDeque<i64>>) -> R) -> R {
        let mut g = match self.m.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        f(&mut g)
    }
    /// Count hits inside the window (after pruning old ones).
    pub fn count(&self, key: &str, window: i64) -> (usize, i64) {
        let t = now();
        self.with(|m| match m.get_mut(key) {
            Some(q) => {
                while q.front().map(|x| *x <= t - window).unwrap_or(false) {
                    q.pop_front();
                }
                let retry = q.front().map(|x| x + window - t).unwrap_or(0).max(1);
                (q.len(), retry)
            }
            None => (0, 0),
        })
    }
    pub fn record(&self, key: &str) {
        let t = now();
        self.with(|m| m.entry(key.to_string()).or_default().push_back(t));
    }
    pub fn clear(&self, key: &str) {
        self.with(|m| {
            m.remove(key);
        });
    }
    /// Record a hit unless the limit is reached.
    pub fn hit(&self, key: &str, limit: usize, window: i64) -> ApiResult<()> {
        let (n, retry) = self.count(key, window);
        if n >= limit {
            return Err(rate_limited(retry));
        }
        self.record(key);
        Ok(())
    }
    pub fn check(&self, key: &str, limit: usize, window: i64) -> ApiResult<()> {
        let (n, retry) = self.count(key, window);
        if n >= limit {
            return Err(rate_limited(retry));
        }
        Ok(())
    }
    pub fn prune(&self) {
        let t = now();
        self.with(|m| m.retain(|_, q| q.back().map(|x| *x > t - 7200).unwrap_or(false)));
    }
}

pub fn rate_limited(retry: i64) -> ApiError {
    ApiError::new(StatusCode::TOO_MANY_REQUESTS, "rate_limited", "嘗試太多次，請稍後再試").with(serde_json::json!({ "retry_after_sec": retry }))
}

// ------------------------------------------------------------------ JSON extractor with JSON errors

pub struct J<T>(pub T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for J<T> {
    type Rejection = ApiError;
    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        match axum::Json::<T>::from_request(req, state).await {
            Ok(axum::Json(v)) => Ok(J(v)),
            Err(e) => Err(ApiError::new(e.status(), "bad_request", format!("請求格式不正確：{}", e.body_text()))),
        }
    }
}

// ------------------------------------------------------------------ admin auth

#[derive(Clone, Debug)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub display_name: String,
    pub role: String,
    pub company_id: Option<i64>,
    pub company_name: Option<String>,
    pub must_change: bool,
}

impl User {
    pub fn is_platform(&self) -> bool {
        self.role == "platform"
    }
    pub fn can_company(&self, cid: i64) -> bool {
        self.is_platform() || self.company_id == Some(cid)
    }
    pub fn actor(&self) -> String {
        match &self.company_name {
            Some(c) if !self.is_platform() => format!("{}（{}）", self.display_name, c),
            _ => self.display_name.clone(),
        }
    }
    pub fn json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id, "username": self.username, "display_name": self.display_name, "role": self.role,
            "company_id": self.company_id, "company_name": self.company_name, "must_change_password": self.must_change,
        })
    }
    /// None = all companies.
    pub fn scope(&self) -> Option<i64> {
        if self.is_platform() {
            None
        } else {
            Some(self.company_id.unwrap_or(-1))
        }
    }
}

pub const SESSION_COOKIE: &str = "fde_session";
pub const SESSION_MAX: i64 = 7 * 86400;
pub const SESSION_IDLE: i64 = 86400;

fn cookie_value(parts: &Parts, name: &str) -> Option<String> {
    cookie_from_headers(&parts.headers, name)
}

pub fn cookie_from_headers(h: &axum::http::HeaderMap, name: &str) -> Option<String> {
    for v in h.get_all(axum::http::header::COOKIE) {
        let Ok(s) = v.to_str() else { continue };
        for c in s.split(';') {
            let c = c.trim();
            if let Some(rest) = c.strip_prefix(name) {
                if let Some(val) = rest.strip_prefix('=') {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

pub fn load_user(conn: &rusqlite::Connection, user_id: i64) -> rusqlite::Result<Option<(User, bool)>> {
    conn.query_row(
        "SELECT u.id,u.username,u.display_name,u.role,u.company_id,c.name,u.must_change_password,u.active,COALESCE(c.active,1)
         FROM users u LEFT JOIN companies c ON c.id=u.company_id WHERE u.id=?1",
        [user_id],
        |r| {
            let active = r.get::<_, i64>(7)? != 0 && r.get::<_, i64>(8)? != 0;
            Ok((
                User {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    display_name: r.get(2)?,
                    role: r.get(3)?,
                    company_id: r.get(4)?,
                    company_name: r.get(5)?,
                    must_change: r.get::<_, i64>(6)? != 0,
                },
                active,
            ))
        },
    )
    .optional()
}

async fn session_user(parts: &Parts, st: &St) -> ApiResult<User> {
    let login = || ApiError::new(StatusCode::UNAUTHORIZED, "login_required", "請先登入");
    let token = cookie_value(parts, SESSION_COOKIE).ok_or_else(login)?;
    let th = sha256_hex(token.as_bytes());
    let conn = st.db.lock();
    let t = now();
    let row: Option<(i64, i64, i64)> = conn
        .query_row("SELECT user_id,created_at,last_seen FROM sessions WHERE token_hash=?1", [&th], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .optional()?;
    let (uid, created, seen) = row.ok_or_else(login)?;
    if t - created > SESSION_MAX || t - seen > SESSION_IDLE {
        conn.execute("DELETE FROM sessions WHERE token_hash=?1", [&th])?;
        return Err(login());
    }
    let (user, active) = load_user(&conn, uid)?.ok_or_else(login)?;
    if !active {
        conn.execute("DELETE FROM sessions WHERE user_id=?1", [uid])?;
        return Err(ApiError::new(StatusCode::UNAUTHORIZED, "login_required", "帳號已停用"));
    }
    if t - seen > 60 {
        conn.execute("UPDATE sessions SET last_seen=?1 WHERE token_hash=?2", params![t, th])?;
    }
    Ok(user)
}

/// Logged in, password already set.
pub struct Admin(pub User);
/// Logged in; may still have to change the one-time password.
pub struct AdminAny(pub User);

impl FromRequestParts<St> for Admin {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &St) -> Result<Self, Self::Rejection> {
        let u = session_user(parts, st).await?;
        if u.must_change {
            return Err(ApiError::new(StatusCode::FORBIDDEN, "password_change_required", "請先修改一次性密碼"));
        }
        Ok(Admin(u))
    }
}

impl FromRequestParts<St> for AdminAny {
    type Rejection = ApiError;
    async fn from_request_parts(parts: &mut Parts, st: &St) -> Result<Self, Self::Rejection> {
        Ok(AdminAny(session_user(parts, st).await?))
    }
}

pub fn create_session(conn: &rusqlite::Connection, user_id: i64) -> rusqlite::Result<String> {
    let token = random_token(32);
    let t = now();
    conn.execute("INSERT INTO sessions(token_hash,user_id,created_at,last_seen) VALUES(?1,?2,?3,?3)", params![sha256_hex(token.as_bytes()), user_id, t])?;
    Ok(token)
}

pub fn session_cookie(token: &str) -> HeaderValue {
    HeaderValue::from_str(&format!("{SESSION_COOKIE}={token}; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age={SESSION_MAX}"))
        .unwrap_or_else(|_| HeaderValue::from_static(""))
}

pub fn clear_cookie() -> HeaderValue {
    HeaderValue::from_static("fde_session=; HttpOnly; Secure; SameSite=Strict; Path=/; Max-Age=0")
}

// ------------------------------------------------------------------ middleware

async fn csrf(req: Request, next: Next) -> Result<Response, ApiError> {
    let safe = matches!(*req.method(), Method::GET | Method::HEAD | Method::OPTIONS);
    if !safe && req.headers().get("x-fde-admin").and_then(|v| v.to_str().ok()) != Some("1") {
        return Err(ApiError::new(StatusCode::FORBIDDEN, "csrf", "缺少 X-FDE-Admin 標頭"));
    }
    Ok(next.run(req).await)
}

async fn headers(req: Request, next: Next) -> Response {
    let api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    if api && !h.contains_key("cache-control") {
        h.insert("cache-control", HeaderValue::from_static("no-store"));
    }
    res
}

// ------------------------------------------------------------------ router

pub fn router(st: St) -> Router {
    let device = Router::new()
        .route("/api/v1/enroll", post(device_api::enroll))
        .route("/api/v1/heartbeat", post(device_api::heartbeat))
        .route("/api/v1/commands/{id}/result", post(device_api::command_result))
        .route("/api/v1/uploads", post(device_api::upload_open))
        .route("/api/v1/uploads/{id}", put(device_api::upload_put))
        .route("/api/v1/uploads/{id}/complete", post(device_api::upload_complete));
    let admin = Router::new()
        .route("/api/admin/login", post(admin::login))
        .route("/api/admin/logout", post(admin::logout))
        .route("/api/admin/me", get(admin::me))
        .route("/api/admin/me/password", post(admin::change_password))
        .route("/api/admin/setup/{token}", get(admin::setup_info).post(admin::setup_finish))
        .route("/api/admin/badge", get(admin::badge))
        .route("/api/admin/overview", get(admin::overview))
        .route("/api/admin/devices/{id}", get(admin::device_detail))
        .route("/api/admin/devices/{id}/commands", post(admin::device_command))
        .route("/api/admin/devices/{id}/package-dates", get(admin::package_dates))
        .route("/api/admin/devices/{id}/packages", get(admin::packages))
        .route("/api/admin/devices/{id}/packages/{upload_id}/download", get(admin::package_download))
        .route("/api/admin/devices/{id}/download", get(admin::day_download))
        .route("/api/admin/alerts", get(admin::alerts))
        .route("/api/admin/alerts/{id}/close", post(admin::alert_close))
        .route("/api/admin/alert-rules", get(admin::rules_get).put(admin::rules_put))
        .route("/api/admin/uploads", get(admin::uploads))
        .route("/api/admin/settings", get(admin::settings_get))
        .route("/api/admin/settings/save", post(admin::settings_save))
        .route("/api/admin/events", get(admin::events))
        .route("/api/admin/companies", get(admin::companies).post(admin::company_create))
        .route("/api/admin/companies/{id}", patch(admin::company_patch))
        .route("/api/admin/companies/{id}/admins", post(admin::company_admin_create))
        .route("/api/admin/admins/{id}/reset", post(admin::admin_reset))
        .route("/api/admin/companies/{id}/keys", get(admin::keys).post(admin::key_create))
        .route("/api/admin/keys/{id}", patch(admin::key_patch))
        .route("/api/admin/keys/{id}/{action}", post(admin::key_action))
        .route("/api/admin/server", get(admin::server_info))
        .route("/api/admin/server/retention", put(admin::retention_put))
        .route("/api/admin/test/cleanup", post(admin::test_cleanup))
        .route("/api/admin/test/disk", post(admin::test_disk))
        .layer(middleware::from_fn(csrf));
    Router::new()
        .merge(device)
        .merge(admin)
        .fallback(web::static_handler)
        .layer(middleware::from_fn(headers))
        .with_state(st)
}

// ------------------------------------------------------------------ background work

fn tick(st: &AppState) -> rusqlite::Result<()> {
    let conn = st.db.lock();
    logic::evaluate_all(&conn, st.cfg.display_offset_min)?;
    let t = now();
    // hourly upload summary events, one per company
    let cur = hour_start(t, st.cfg.display_offset_min);
    let mut next: i64 = db::meta_get(&conn, "upload_events_next")?.and_then(|s| s.parse().ok()).unwrap_or(cur);
    let companies = logic::load_companies(&conn)?;
    let mut guard = 0;
    while next + 3600 <= t && guard < 48 {
        for c in companies.values() {
            let (n, bytes): (i64, Option<i64>) = conn.query_row(
                "SELECT COUNT(DISTINCT device_id), SUM(size) FROM uploads WHERE status='complete' AND company_id=?1 AND completed_at>=?2 AND completed_at<?3",
                params![c.id, next, next + 3600],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?;
            if n > 0 {
                let text = format!("{} {} 台完成上傳，共 {}（{}–{}）", c.short(), n, fmt_mb(bytes.unwrap_or(0)), fmt_hm(next, st.cfg.display_offset_min), fmt_hm(next + 3600, st.cfg.display_offset_min));
                db::add_event(&conn, next + 3599, "upload", "上傳完成", &text, None, Some(c.id), None)?;
            }
        }
        next += 3600;
        guard += 1;
    }
    if next + 3600 <= t {
        next = cur;
    }
    db::meta_set(&conn, "upload_events_next", &next.to_string())?;
    // pruning
    conn.execute("DELETE FROM hb_log WHERE ts<?1", [t - 15 * 86400])?;
    conn.execute("DELETE FROM sessions WHERE created_at<?1 OR last_seen<?2", params![t - SESSION_MAX, t - SESSION_IDLE])?;
    conn.execute("DELETE FROM client_events_seen WHERE seen_at<?1", [t - 7 * 86400])?;
    conn.execute("DELETE FROM events WHERE at<?1", [t - 400 * 86400])?;
    conn.execute("DELETE FROM alerts WHERE open=0 AND closed_at<?1", [t - 400 * 86400])?;
    let stale: Vec<String> = {
        let mut q = conn.prepare("SELECT id FROM uploads WHERE status='partial' AND updated_at<?1")?;
        let rows = q.query_map([t - 7 * 86400], |r| r.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in stale {
        let _ = std::fs::remove_file(device_api::partial_path(&st.cfg.data_dir, &id));
        conn.execute("DELETE FROM uploads WHERE id=?1", [&id])?;
    }
    // server disk alert (free space < max(20 GB, 10 %))
    storage::evaluate_disk(&conn, st.disk(), st.cfg.display_offset_min)?;
    drop(conn);
    sweep_tmp(&st.cfg.data_dir, 3600);
    st.limiter.prune();
    // upload retention: once a day at 03:00 platform time
    match storage::daily_cleanup(&st.db, &st.cfg.data_dir, st.cfg.display_offset_min) {
        Ok(Some(r)) => tracing::info!("daily cleanup: deleted {} packages ({} bytes), {} failed, keep from {:?}", r.packages, r.bytes, r.failed, r.keep_from),
        Ok(None) => {}
        Err(e) => tracing::error!("daily cleanup failed: {e}"),
    }
    Ok(())
}

/// Remove leftover day-bundle files (e.g. when a download was cancelled).
fn sweep_tmp(data_dir: &std::path::Path, older_than_sec: u64) {
    let Ok(rd) = std::fs::read_dir(data_dir.join("tmp")) else { return };
    for ent in rd.flatten() {
        let old = ent.metadata().ok().and_then(|m| m.modified().ok()).and_then(|m| m.elapsed().ok()).map(|e| e.as_secs() >= older_than_sec).unwrap_or(false);
        if old && ent.file_type().map(|t| t.is_file()).unwrap_or(false) {
            let _ = std::fs::remove_file(ent.path());
        }
    }
}

pub fn spawn_background(st: St) {
    tokio::spawn(async move {
        let mut iv = tokio::time::interval(Duration::from_secs(30));
        iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            iv.tick().await;
            let s = st.clone();
            match tokio::task::spawn_blocking(move || tick(&s)).await {
                Ok(Err(e)) => tracing::error!("background tick failed: {e}"),
                Err(e) => tracing::error!("background tick panicked: {e}"),
                _ => {}
            }
        }
    });
}

// ------------------------------------------------------------------ serve

pub async fn serve(cfg: Config) -> Result<(), String> {
    let ip = cfg.public_ip.ok_or("public_ip 未設定：請在設定檔寫 public_ip，或設定環境變數 FDE_PUBLIC_IP")?;
    for sub in ["uploads/.partial", "tmp"] {
        std::fs::create_dir_all(cfg.data_dir.join(sub)).map_err(|e| format!("無法建立 {}：{e}", cfg.data_dir.join(sub).display()))?;
    }
    sweep_tmp(&cfg.data_dir, 0);
    let tls = crate::tls::ensure_cert(&cfg.data_dir, Some(ip))?;
    let db = Db::open(&cfg.data_dir)?;
    let rustls_cfg = crate::tls::server_config(&tls)?;
    let addr = SocketAddr::new(cfg.bind, cfg.port);
    let st: St = Arc::new(AppState {
        db,
        cfg: cfg.clone(),
        tls: tls.clone(),
        limiter: RateLimiter::default(),
        busy_uploads: Mutex::new(HashSet::new()),
        bundle_slots: tokio::sync::Semaphore::new(2),
        started_at: now(),
        disk_override: Mutex::new(None),
    });
    spawn_background(st.clone());
    let app = router(st);
    let handle = axum_server::Handle::new();
    let h2 = handle.clone();
    tokio::spawn(async move {
        shutdown_signal().await;
        tracing::info!("shutting down");
        h2.graceful_shutdown(Some(Duration::from_secs(5)));
    });
    tracing::info!("fde-server {} listening on https://{addr} (admin: {}, fingerprint {})", env!("CARGO_PKG_VERSION"), cfg.admin_url(), tls.fp_b32);
    if cfg.test_hooks {
        tracing::warn!("FDE_TEST_HOOKS is on: /api/admin/test/* is enabled (test servers only)");
    }
    let rc = axum_server::tls_rustls::RustlsConfig::from_config(Arc::new(rustls_cfg));
    axum_server::bind_rustls(addr, rc)
        .handle(handle)
        .serve(app.into_make_service_with_connect_info::<SocketAddr>())
        .await
        .map_err(|e| format!("無法在 {addr} 啟動：{e}"))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    let term = async {
        if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            s.recv().await;
        }
    };
    tokio::select! { _ = ctrl_c => {}, _ = term => {} }
}
