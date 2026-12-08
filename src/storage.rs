//! Upload retention (daily cleanup of old packages) and the server disk-space alert (API.md §4.7, §4.8).
use crate::db::{self, add_event, Db};
use crate::device_api::package_path;
use crate::util::*;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value};
use std::path::Path;

/// Allowed retention values in days; 0 = keep forever.
pub const RETENTION_OPTIONS: &[i64] = &[30, 90, 180, 365, 0];
pub const RETENTION_DEFAULT: i64 = 180;
/// The daily cleanup runs at 03:00 platform time.
pub const CLEANUP_MINUTE: i64 = 3 * 60;
/// `device_id` / `company_id` stored for alerts that belong to the server, not to a device.
pub const SERVER_SCOPE: i64 = 0;
pub const DISK_RULE: &str = "disk";
/// Disk alert line: free space below max(20 GiB, 10 % of the disk).
pub const DISK_MIN_FREE: u64 = 20 * 1024 * 1024 * 1024;

const META_DAYS: &str = "retention_days";
const META_NEXT: &str = "cleanup_next_at";
const META_LAST: &str = "cleanup_last";

// ------------------------------------------------------------------ retention setting

pub fn retention_days(conn: &Connection) -> rusqlite::Result<i64> {
    let v = db::meta_get(conn, META_DAYS)?.and_then(|s| s.parse::<i64>().ok());
    Ok(match v {
        Some(d) if RETENTION_OPTIONS.contains(&d) => d,
        _ => RETENTION_DEFAULT,
    })
}

pub fn days_text(days: i64) -> String {
    if days == 0 {
        "永久".into()
    } else {
        format!("{days} 天")
    }
}

/// First record date that is kept ("YYYY-MM-DD"): packages dated before it are expired. None = keep forever.
pub fn keep_from(now: i64, offset_min: i32, days: i64) -> Option<String> {
    if days <= 0 {
        return None;
    }
    Some(fmt_date(day_start(now, offset_min) - days * 86400, offset_min))
}

/// Next 03:00 (platform time) strictly after `now`.
pub fn next_cleanup_at(now: i64, offset_min: i32) -> i64 {
    let t = day_start(now, offset_min) + CLEANUP_MINUTE * 60;
    if t > now {
        t
    } else {
        t + 86400
    }
}

/// Is `date` past the retention period right now?
pub fn is_expired(conn: &Connection, now: i64, offset_min: i32, date: &str) -> rusqlite::Result<bool> {
    let days = retention_days(conn)?;
    Ok(keep_from(now, offset_min, days).map(|k| date < k.as_str()).unwrap_or(false))
}

pub fn expired_error() -> ApiError {
    ApiError::new(axum::http::StatusCode::GONE, "expired", "已超過保留期，已刪除")
}

fn count_before(conn: &Connection, date: &str) -> rusqlite::Result<(i64, i64)> {
    conn.query_row(
        "SELECT COUNT(*), COALESCE(SUM(size),0) FROM uploads WHERE status='complete' AND date<?1",
        [date],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
}

/// Retention block of GET /api/admin/server (platform admins only).
pub fn retention_json(conn: &Connection, now: i64, offset_min: i32) -> rusqlite::Result<Value> {
    let days = retention_days(conn)?;
    let (stored_n, stored_b): (i64, i64) =
        conn.query_row("SELECT COUNT(*), COALESCE(SUM(size),0) FROM uploads WHERE status='complete'", [], |r| Ok((r.get(0)?, r.get(1)?)))?;
    let earliest: Option<String> = conn.query_row("SELECT MIN(date) FROM uploads WHERE status='complete'", [], |r| r.get(0))?;
    let mut impact = Vec::new();
    for d in RETENTION_OPTIONS {
        let kf = keep_from(now, offset_min, *d);
        let (n, b) = match &kf {
            Some(k) => count_before(conn, k)?,
            None => (0, 0),
        };
        impact.push(json!({ "days": d, "keep_from": kf, "packages": n, "bytes": b }));
    }
    let next = db::meta_get(conn, META_NEXT)?.and_then(|s| s.parse::<i64>().ok()).unwrap_or_else(|| next_cleanup_at(now, offset_min));
    let last = db::meta_get(conn, META_LAST)?.and_then(|s| serde_json::from_str::<Value>(&s).ok());
    Ok(json!({
        "days": days,
        "default_days": RETENTION_DEFAULT,
        "options": RETENTION_OPTIONS,
        "keep_from": keep_from(now, offset_min, days),
        "earliest_date": earliest,
        "stored": { "packages": stored_n, "bytes": stored_b },
        "cleanup_time": "03:00",
        "next_run_at": next,
        "last_run": last,
        "impact": impact,
    }))
}

/// Save a new retention value. Returns false when it was already set to that.
pub fn set_retention(conn: &Connection, days: i64, actor: &str) -> Result<bool, ApiError> {
    if !RETENTION_OPTIONS.contains(&days) {
        return Err(ApiError::bad("保留天數只能是 30、90、180、365 或 0（永久）"));
    }
    let old = retention_days(conn)?;
    let explicit = db::meta_get(conn, META_DAYS)?.is_some();
    if old == days && explicit {
        return Ok(false);
    }
    db::meta_set(conn, META_DAYS, &days.to_string())?;
    if old != days {
        let text = format!("{actor} 把上傳資料保留天數從「{}」改成「{}」（每天 03:00 自動清理）", days_text(old), days_text(days));
        add_event(conn, now(), "setting", "上傳資料保留天數", &text, None, None, Some(actor))?;
    }
    Ok(old != days)
}

// ------------------------------------------------------------------ cleanup

#[derive(Debug, Clone)]
pub struct CleanupResult {
    pub at: i64,
    pub days: i64,
    pub keep_from: Option<String>,
    pub packages: i64,
    pub bytes: i64,
    pub failed: i64,
    pub earliest: Option<String>,
}

impl CleanupResult {
    pub fn json(&self) -> Value {
        json!({
            "at": self.at, "days": self.days, "keep_from": self.keep_from, "packages": self.packages, "bytes": self.bytes,
            "failed": self.failed, "earliest_date": self.earliest,
        })
    }
}

fn remove_package(data_dir: &Path, company_id: i64, device_id: i64, date: &str, package_id: &str) -> std::io::Result<()> {
    let p = package_path(data_dir, company_id, device_id, date, package_id);
    match std::fs::remove_file(&p) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // drop the now-empty <date>/, <device>/, <company>/ folders (remove_dir refuses non-empty ones)
    let mut dir = p.parent().map(|d| d.to_path_buf());
    for _ in 0..3 {
        let Some(d) = dir else { break };
        if std::fs::remove_dir(&d).is_err() {
            break;
        }
        dir = d.parent().map(|x| x.to_path_buf());
    }
    Ok(())
}

/// Delete every complete package whose record date is past the retention period (files + rows),
/// log one event when something was deleted, and remember the result. Holds the DB lock only briefly.
pub fn run_cleanup(db: &Db, data_dir: &Path, offset_min: i32) -> Result<CleanupResult, String> {
    let e = |x: rusqlite::Error| x.to_string();
    let t = now();
    let (days, kf, rows) = {
        let conn = db.lock();
        let days = retention_days(&conn).map_err(e)?;
        let kf = keep_from(t, offset_min, days);
        let rows: Vec<(String, i64, i64, String, String, i64)> = match &kf {
            Some(k) => {
                let mut q = conn
                    .prepare("SELECT id,company_id,device_id,date,package_id,size FROM uploads WHERE status='complete' AND date<?1 ORDER BY date")
                    .map_err(e)?;
                let it = q.query_map([k], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?))).map_err(e)?;
                it.collect::<rusqlite::Result<_>>().map_err(e)?
            }
            None => Vec::new(),
        };
        (days, kf, rows)
    };
    let mut done: Vec<(String, i64)> = Vec::new();
    let mut failed = 0i64;
    for (id, cid, did, date, pid, size) in &rows {
        match remove_package(data_dir, *cid, *did, date, pid) {
            Ok(()) => done.push((id.clone(), *size)),
            Err(err) => {
                failed += 1;
                tracing::warn!("cleanup: cannot delete package {pid} ({date}) of device {did}: {err}");
            }
        }
    }
    let mut conn = db.lock();
    let tx = conn.transaction().map_err(e)?;
    let mut packages = 0i64;
    let mut bytes = 0i64;
    for (id, size) in &done {
        let n = tx.execute("DELETE FROM uploads WHERE id=?1 AND status='complete'", [id]).map_err(e)?;
        if n > 0 {
            packages += 1;
            bytes += size;
        }
    }
    let earliest: Option<String> = tx.query_row("SELECT MIN(date) FROM uploads WHERE status='complete'", [], |r| r.get(0)).map_err(e)?;
    if packages > 0 || failed > 0 {
        let mut text = format!(
            "依保留天數（{}）刪除記錄日期在 {} 之前的 {} 包、{}",
            days_text(days),
            kf.as_deref().unwrap_or("—"),
            packages,
            fmt_size(bytes)
        );
        match &earliest {
            Some(d) => text.push_str(&format!("；現在最早的資料是 {d}")),
            None => text.push_str("；伺服器上已經沒有上傳資料"),
        }
        if failed > 0 {
            text.push_str(&format!("。另有 {failed} 包刪除失敗，下次清理會再試"));
        }
        add_event(&tx, t, "upload", "過期資料清理", &text, None, None, None).map_err(e)?;
    }
    let res = CleanupResult { at: t, days, keep_from: kf, packages, bytes, failed, earliest };
    db::meta_set(&tx, META_LAST, &res.json().to_string()).map_err(e)?;
    tx.commit().map_err(e)?;
    Ok(res)
}

/// Called from the 30 s background loop: runs the cleanup once a day at 03:00 (or right after start-up
/// if 03:00 was missed while the server was down).
pub fn daily_cleanup(db: &Db, data_dir: &Path, offset_min: i32) -> Result<Option<CleanupResult>, String> {
    let t = now();
    {
        let conn = db.lock();
        let next = db::meta_get(&conn, META_NEXT).map_err(|x| x.to_string())?.and_then(|s| s.parse::<i64>().ok());
        match next {
            None => {
                db::meta_set(&conn, META_NEXT, &next_cleanup_at(t, offset_min).to_string()).map_err(|x| x.to_string())?;
                return Ok(None);
            }
            Some(n) if t < n => return Ok(None),
            _ => {}
        }
        // schedule the next run first, so a failing cleanup is not retried every 30 s
        db::meta_set(&conn, META_NEXT, &next_cleanup_at(t, offset_min).to_string()).map_err(|x| x.to_string())?;
    }
    run_cleanup(db, data_dir, offset_min).map(Some)
}

/// "512 MB", "3.21 GB", "50 GB", "17.5 GB" (powers of 1024, like the admin UI).
pub fn fmt_size(bytes: i64) -> String {
    let g = bytes as f64 / 1_073_741_824.0;
    if g < 1.0 {
        return fmt_mb(bytes);
    }
    let s = if g < 10.0 { format!("{g:.2}") } else { format!("{g:.1}") };
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    format!("{s} GB")
}

// ------------------------------------------------------------------ disk alert

#[derive(Debug, Clone, Copy)]
pub struct Disk {
    pub total: u64,
    pub free: u64,
}

impl Disk {
    pub fn threshold(&self) -> u64 {
        DISK_MIN_FREE.max(self.total / 10)
    }
    pub fn low(&self) -> bool {
        self.free < self.threshold()
    }
    pub fn pct_free(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            self.free as f64 * 100.0 / self.total as f64
        }
    }
}

pub fn open_disk_alert(conn: &Connection) -> rusqlite::Result<Option<(i64, i64, String)>> {
    conn.query_row(
        "SELECT id,since,severity FROM alerts WHERE device_id=?1 AND rule=?2 AND open=1 ORDER BY id DESC LIMIT 1",
        params![SERVER_SCOPE, DISK_RULE],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )
    .optional()
}

/// Disk part of the server info / uploads responses (platform admins only).
pub fn disk_json(conn: &Connection, disk: Option<Disk>, uploads_bytes: i64) -> rusqlite::Result<Value> {
    let alert = open_disk_alert(conn)?.map(|(id, since, sev)| json!({ "id": id, "since": since, "severity": sev }));
    Ok(match disk {
        Some(d) => json!({
            "total_bytes": d.total, "free_bytes": d.free, "uploads_bytes": uploads_bytes,
            "alert_threshold_bytes": d.threshold(), "low": d.low(), "alert": alert,
        }),
        None => json!({
            "total_bytes": null, "free_bytes": null, "uploads_bytes": uploads_bytes,
            "alert_threshold_bytes": null, "low": null, "alert": alert,
        }),
    })
}

/// Open / update / close the server's disk alert. `disk` None (statvfs failed) leaves things as they are.
pub fn evaluate_disk(conn: &Connection, disk: Option<Disk>, offset_min: i32) -> rusqlite::Result<()> {
    let Some(d) = disk else { return Ok(()) };
    let t = now();
    let open = open_disk_alert(conn)?;
    if d.low() {
        let title = "伺服器硬碟空間不足".to_string();
        let body = format!(
            "剩下 {}（{:.0}%），低於警戒線 {}（硬碟的 10% 與 20 GB 取較大者）。空間用完時電腦的上傳會被伺服器拒絕，資料先留在電腦上、積壓量會上升。可以到「伺服器資訊」縮短上傳資料保留天數，或加大硬碟。",
            fmt_size(d.free as i64),
            d.pct_free(),
            fmt_size(d.threshold() as i64)
        );
        if let Some((id, _, _)) = open {
            conn.execute("UPDATE alerts SET title=?1, body=?2 WHERE id=?3", params![title, body, id])?;
            return Ok(());
        }
        let suppressed: Option<i64> = conn
            .query_row("SELECT 1 FROM alert_suppress WHERE device_id=?1 AND rule=?2", params![SERVER_SCOPE, DISK_RULE], |r| r.get(0))
            .optional()?;
        if suppressed.is_some() {
            return Ok(());
        }
        conn.execute(
            "INSERT INTO alerts(device_id,company_id,rule,item,severity,title,body,since,opened_at,open) VALUES(?1,?1,?2,NULL,'crit',?3,?4,?5,?5,1)",
            params![SERVER_SCOPE, DISK_RULE, title, body, t],
        )?;
        add_event(conn, t, "alert", "告警（嚴重）", &title, None, None, None)?;
    } else {
        if let Some((id, _, _)) = open {
            let reason = format!("{} 空間已恢復（剩 {}）", fmt_hm(t, offset_min), fmt_size(d.free as i64));
            conn.execute("UPDATE alerts SET open=0, closed_at=?1, closed_reason=?2 WHERE id=?3", params![t, reason, id])?;
        }
        conn.execute("DELETE FROM alert_suppress WHERE device_id=?1 AND rule=?2", params![SERVER_SCOPE, DISK_RULE])?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmpdir(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("fde-storage-{tag}-{}-{}", std::process::id(), random_hex(4)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn dates() {
        // 2026-12-08 10:00 +08:00
        let now = 1796695200;
        assert_eq!(fmt_date(now, 480), "2026-12-08");
        assert_eq!(keep_from(now, 480, 180).as_deref(), Some("2026-06-11"));
        assert_eq!(keep_from(now, 480, 30).as_deref(), Some("2026-11-08"));
        assert_eq!(keep_from(now, 480, 0), None);
        // next 03:00 local
        let n = next_cleanup_at(now, 480);
        assert_eq!(fmt_hm(n, 480), "03:00");
        assert_eq!(fmt_date(n, 480), "2026-12-09");
        let early = day_start(now, 480) + 3600; // 01:00
        assert_eq!(fmt_date(next_cleanup_at(early, 480), 480), "2026-12-08");
        let exact = day_start(now, 480) + CLEANUP_MINUTE * 60;
        assert_eq!(next_cleanup_at(exact, 480), exact + 86400);
    }

    #[test]
    fn sizes() {
        let g = 1i64 << 30;
        assert_eq!(fmt_size(g / 2), "512 MB");
        assert_eq!(fmt_size(20 * g), "20 GB");
        assert_eq!(fmt_size(100 * g), "100 GB");
        assert_eq!(fmt_size(g * 321 / 100), "3.21 GB");
        assert_eq!(fmt_size(g * 175 / 10), "17.5 GB");
    }

    #[test]
    fn disk_line() {
        let gb = 1u64 << 30;
        assert_eq!(Disk { total: 100 * gb, free: 30 * gb }.threshold(), 20 * gb);
        assert!(!Disk { total: 100 * gb, free: 30 * gb }.low());
        assert!(Disk { total: 100 * gb, free: 19 * gb }.low());
        assert_eq!(Disk { total: 1000 * gb, free: 0 }.threshold(), 100 * gb);
        assert!(Disk { total: 1000 * gb, free: 99 * gb }.low());
        assert!(!Disk { total: 1000 * gb, free: 100 * gb }.low());
    }

    #[test]
    fn cleanup_deletes_files_and_rows() {
        let dir = tmpdir("cleanup");
        let db = Db::open(&dir).unwrap();
        let t = now();
        let old = fmt_date(t - 200 * 86400, 480);
        let edge = keep_from(t, 480, 180).unwrap();
        let fresh = fmt_date(t, 480);
        {
            let conn = db.lock();
            for (i, date) in [&old, &old, &edge, &fresh].iter().enumerate() {
                let id = format!("{:032x}", i + 1);
                let pid = format!("p{i}");
                conn.execute(
                    "INSERT INTO uploads(id,device_id,company_id,package_id,date,size,sha256,received,status,created_at,updated_at,completed_at)
                     VALUES(?1,5,2,?2,?3,100,'x',100,'complete',?4,?4,?4)",
                    params![id, pid, date, t],
                )
                .unwrap();
                let p = package_path(&dir, 2, 5, date, &pid);
                std::fs::create_dir_all(p.parent().unwrap()).unwrap();
                std::fs::write(&p, b"zip").unwrap();
            }
            // an unfinished upload with an old date is left alone
            conn.execute(
                "INSERT INTO uploads(id,device_id,company_id,package_id,date,size,sha256,received,status,created_at,updated_at)
                 VALUES('ffffffffffffffffffffffffffffffff',5,2,'partial1',?1,100,'x',10,'partial',?2,?2)",
                params![old, t],
            )
            .unwrap();
        }
        let r = run_cleanup(&db, &dir, 480).unwrap();
        assert_eq!((r.packages, r.bytes, r.failed), (2, 200, 0));
        assert_eq!(r.earliest.as_deref(), Some(edge.as_str()));
        assert!(!package_path(&dir, 2, 5, &old, "p0").exists());
        assert!(!dir.join("uploads/2/5").join(&old).exists(), "empty date folder removed");
        assert!(package_path(&dir, 2, 5, &edge, "p2").exists());
        assert!(package_path(&dir, 2, 5, &fresh, "p3").exists());
        {
            let conn = db.lock();
            let n: i64 = conn.query_row("SELECT COUNT(*) FROM uploads", [], |r| r.get(0)).unwrap();
            assert_eq!(n, 3);
            let ev: String = conn.query_row("SELECT text FROM events WHERE title='過期資料清理'", [], |r| r.get(0)).unwrap();
            assert!(ev.contains("2 包") && ev.contains(&edge), "{ev}");
            assert!(is_expired(&conn, t, 480, &old).unwrap());
            assert!(!is_expired(&conn, t, 480, &edge).unwrap());
            // forever: nothing expires and nothing is deleted
            set_retention(&conn, 0, "test").unwrap();
            assert!(!is_expired(&conn, t, 480, "2000-01-01").unwrap());
        }
        let r = run_cleanup(&db, &dir, 480).unwrap();
        assert_eq!(r.packages, 0);
        {
            let conn = db.lock();
            assert!(set_retention(&conn, 7, "test").is_err());
            set_retention(&conn, 30, "test").unwrap();
        }
        let r = run_cleanup(&db, &dir, 480).unwrap();
        assert_eq!(r.packages, 1, "the 180-day edge package is past 30 days");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_alert_opens_and_closes() {
        let dir = tmpdir("disk");
        let db = Db::open(&dir).unwrap();
        let conn = db.lock();
        let gb = 1u64 << 30;
        evaluate_disk(&conn, Some(Disk { total: 100 * gb, free: 50 * gb }), 480).unwrap();
        assert!(open_disk_alert(&conn).unwrap().is_none());
        evaluate_disk(&conn, Some(Disk { total: 100 * gb, free: 5 * gb }), 480).unwrap();
        let (id, _, sev) = open_disk_alert(&conn).unwrap().unwrap();
        assert_eq!(sev, "crit");
        evaluate_disk(&conn, Some(Disk { total: 100 * gb, free: 4 * gb }), 480).unwrap();
        assert_eq!(open_disk_alert(&conn).unwrap().unwrap().0, id, "one open alert, updated in place");
        evaluate_disk(&conn, None, 480).unwrap();
        assert!(open_disk_alert(&conn).unwrap().is_some(), "unknown disk state keeps the alert");
        evaluate_disk(&conn, Some(Disk { total: 100 * gb, free: 60 * gb }), 480).unwrap();
        assert!(open_disk_alert(&conn).unwrap().is_none());
        let reason: String = conn.query_row("SELECT closed_reason FROM alerts WHERE id=?1", [id], |r| r.get(0)).unwrap();
        assert!(reason.contains("空間已恢復"), "{reason}");
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM events WHERE type='alert' AND device_id IS NULL AND company_id IS NULL", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        drop(conn);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
