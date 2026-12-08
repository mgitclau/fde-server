//! SQLite storage. One connection behind a mutex: the load is a few dozen devices.
use rusqlite::{params, Connection, OptionalExtension};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

#[derive(Clone)]
pub struct Db(Arc<Mutex<Connection>>);

impl Db {
    pub fn open(data_dir: &Path) -> Result<Db, String> {
        std::fs::create_dir_all(data_dir).map_err(|e| format!("無法建立資料夾 {}：{e}", data_dir.display()))?;
        let path = data_dir.join("fde.db");
        let conn = Connection::open(&path).map_err(|e| format!("無法開啟資料庫 {}：{e}", path.display()))?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=ON; PRAGMA busy_timeout=10000;",
        )
        .map_err(|e| e.to_string())?;
        migrate(&conn).map_err(|e| format!("資料庫初始化失敗：{e}"))?;
        Ok(Db(Arc::new(Mutex::new(conn))))
    }

    pub fn lock(&self) -> MutexGuard<'_, Connection> {
        match self.0.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        }
    }
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS meta (k TEXT PRIMARY KEY, v TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS companies (
  id INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  region TEXT NOT NULL,
  prefix TEXT NOT NULL,
  utc_offset_min INTEGER NOT NULL,
  contact_name TEXT NOT NULL DEFAULT '',
  contact_email TEXT NOT NULL DEFAULT '',
  active INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL,
  next_device_no INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE IF NOT EXISTS users (
  id INTEGER PRIMARY KEY,
  username TEXT NOT NULL UNIQUE COLLATE NOCASE,
  display_name TEXT NOT NULL,
  role TEXT NOT NULL CHECK (role IN ('platform','company')),
  company_id INTEGER REFERENCES companies(id),
  password_hash TEXT,
  must_change_password INTEGER NOT NULL DEFAULT 0,
  setup_token_hash TEXT,
  setup_expires INTEGER,
  active INTEGER NOT NULL DEFAULT 1,
  created_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS sessions (
  token_hash TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
  created_at INTEGER NOT NULL,
  last_seen INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS access_keys (
  id INTEGER PRIMARY KEY,
  company_id INTEGER NOT NULL REFERENCES companies(id),
  user_name TEXT NOT NULL,
  dept TEXT NOT NULL DEFAULT '',
  key_hash TEXT NOT NULL UNIQUE,
  tail TEXT NOT NULL,
  status TEXT NOT NULL CHECK (status IN ('unused','bound','revoked')),
  device_id INTEGER,
  note TEXT NOT NULL DEFAULT '',
  created_at INTEGER NOT NULL,
  created_by TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS devices (
  id INTEGER PRIMARY KEY,
  company_id INTEGER NOT NULL REFERENCES companies(id),
  key_id INTEGER NOT NULL REFERENCES access_keys(id),
  label TEXT NOT NULL,
  machine_hash TEXT NOT NULL,
  token_hash TEXT UNIQUE,
  hostname TEXT NOT NULL DEFAULT '',
  os TEXT NOT NULL DEFAULT '',
  os_family TEXT NOT NULL DEFAULT '',
  app_version TEXT NOT NULL DEFAULT '',
  enrolled_at INTEGER NOT NULL,
  detached_at INTEGER,
  last_hb_at INTEGER,
  last_state TEXT,
  state_since INTEGER,
  last_payload TEXT,
  backlog_mb REAL,
  paused INTEGER,
  config_version_reported INTEGER,
  perm_since TEXT,
  light_since TEXT,
  lost_logged INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS devices_company ON devices(company_id);
CREATE TABLE IF NOT EXISTS hb_log (device_id INTEGER NOT NULL, ts INTEGER NOT NULL, state TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS hb_log_dev_ts ON hb_log(device_id, ts);
CREATE TABLE IF NOT EXISTS settings_layers (scope TEXT PRIMARY KEY, data TEXT NOT NULL, version INTEGER NOT NULL);
CREATE TABLE IF NOT EXISTS alert_rule_layers (scope TEXT PRIMARY KEY, data TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS alerts (
  id INTEGER PRIMARY KEY,
  device_id INTEGER NOT NULL,
  company_id INTEGER NOT NULL,
  rule TEXT NOT NULL,
  item TEXT,
  severity TEXT NOT NULL,
  title TEXT NOT NULL,
  body TEXT NOT NULL,
  since INTEGER NOT NULL,
  opened_at INTEGER NOT NULL,
  open INTEGER NOT NULL DEFAULT 1,
  closed_at INTEGER,
  closed_reason TEXT
);
CREATE INDEX IF NOT EXISTS alerts_open ON alerts(open, device_id);
CREATE TABLE IF NOT EXISTS alert_suppress (
  device_id INTEGER NOT NULL, rule TEXT NOT NULL, item TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (device_id, rule, item)
);
CREATE TABLE IF NOT EXISTS events (
  id INTEGER PRIMARY KEY,
  at INTEGER NOT NULL,
  type TEXT NOT NULL,
  title TEXT NOT NULL,
  text TEXT NOT NULL,
  device_id INTEGER,
  company_id INTEGER,
  actor TEXT
);
CREATE INDEX IF NOT EXISTS events_at ON events(at);
CREATE INDEX IF NOT EXISTS events_device ON events(device_id, at);
CREATE TABLE IF NOT EXISTS client_events_seen (
  device_id INTEGER NOT NULL, type TEXT NOT NULL, at TEXT NOT NULL, seen_at INTEGER NOT NULL,
  PRIMARY KEY (device_id, type, at)
);
CREATE TABLE IF NOT EXISTS commands (
  id INTEGER PRIMARY KEY,
  device_id INTEGER NOT NULL,
  kind TEXT NOT NULL,
  created_at INTEGER NOT NULL,
  created_by TEXT NOT NULL,
  result_at INTEGER,
  ok INTEGER,
  message TEXT
);
CREATE INDEX IF NOT EXISTS commands_device ON commands(device_id, created_at);
CREATE TABLE IF NOT EXISTS uploads (
  id TEXT PRIMARY KEY,
  device_id INTEGER NOT NULL,
  company_id INTEGER NOT NULL,
  package_id TEXT NOT NULL,
  date TEXT NOT NULL,
  size INTEGER NOT NULL,
  sha256 TEXT NOT NULL,
  received INTEGER NOT NULL DEFAULT 0,
  status TEXT NOT NULL CHECK (status IN ('partial','complete')),
  created_at INTEGER NOT NULL,
  updated_at INTEGER NOT NULL,
  completed_at INTEGER,
  UNIQUE (device_id, package_id)
);
CREATE INDEX IF NOT EXISTS uploads_done ON uploads(status, completed_at);
CREATE INDEX IF NOT EXISTS uploads_device ON uploads(device_id, date);
CREATE INDEX IF NOT EXISTS uploads_date ON uploads(status, date);
"#;

fn migrate(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(SCHEMA)?;
    let v: Option<String> = meta_get(conn, "schema_version")?;
    if v.is_none() {
        meta_set(conn, "schema_version", "1")?;
    }
    Ok(())
}

pub fn meta_get(conn: &Connection, k: &str) -> rusqlite::Result<Option<String>> {
    conn.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0)).optional()
}

pub fn meta_set(conn: &Connection, k: &str, v: &str) -> rusqlite::Result<()> {
    conn.execute("INSERT INTO meta(k,v) VALUES(?1,?2) ON CONFLICT(k) DO UPDATE SET v=excluded.v", params![k, v])?;
    Ok(())
}

/// Global monotonically increasing counter (used for settings versions).
pub fn next_counter(conn: &Connection, name: &str) -> rusqlite::Result<i64> {
    let cur: i64 = meta_get(conn, name)?.and_then(|s| s.parse().ok()).unwrap_or(0);
    let n = cur + 1;
    meta_set(conn, name, &n.to_string())?;
    Ok(n)
}

pub fn add_event(
    conn: &Connection,
    at: i64,
    kind: &str,
    title: &str,
    text: &str,
    device_id: Option<i64>,
    company_id: Option<i64>,
    actor: Option<&str>,
) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO events(at,type,title,text,device_id,company_id,actor) VALUES(?1,?2,?3,?4,?5,?6,?7)",
        params![at, kind, title, text, device_id, company_id, actor],
    )?;
    Ok(())
}
