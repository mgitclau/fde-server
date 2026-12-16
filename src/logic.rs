//! Device state, lights, timeline segments, summaries and alert evaluation (API.md §4).
use crate::db::add_event;
use crate::settings::{self, get_bool, get_i64};
use crate::util::*;
use rusqlite::{params, Connection, OptionalExtension, Row, ToSql};
use serde::Deserialize;
use serde_json::{json, Map, Value};
use std::collections::HashMap;

// ------------------------------------------------------------------ companies

#[derive(Clone, Debug)]
pub struct Company {
    pub id: i64,
    pub name: String,
    pub region: String,
    pub prefix: String,
    pub offset: i32,
    pub active: bool,
    pub contact_name: String,
    pub contact_email: String,
    pub created_at: i64,
}

pub fn region_name(r: &str) -> &str {
    match r {
        "TW" => "台灣",
        "JP" => "日本",
        other => other,
    }
}

pub fn region_offset(r: &str) -> Option<i32> {
    match r {
        "TW" => Some(480),
        "JP" => Some(540),
        _ => None,
    }
}

impl Company {
    pub fn short(&self) -> String {
        format!("{}（{}）", self.name, region_name(&self.region))
    }
    pub fn brief(&self) -> Value {
        json!({ "id": self.id, "name": self.name, "short": self.short(), "region": self.region, "utc_offset_min": self.offset })
    }
}

pub fn load_companies(conn: &Connection) -> rusqlite::Result<HashMap<i64, Company>> {
    let mut st = conn.prepare(
        "SELECT id,name,region,prefix,utc_offset_min,active,contact_name,contact_email,created_at FROM companies",
    )?;
    let rows = st.query_map([], |r| {
        Ok(Company {
            id: r.get(0)?,
            name: r.get(1)?,
            region: r.get(2)?,
            prefix: r.get(3)?,
            offset: r.get(4)?,
            active: r.get::<_, i64>(5)? != 0,
            contact_name: r.get(6)?,
            contact_email: r.get(7)?,
            created_at: r.get(8)?,
        })
    })?;
    let mut m = HashMap::new();
    for c in rows {
        let c = c?;
        m.insert(c.id, c);
    }
    Ok(m)
}

// ------------------------------------------------------------------ snapshot

/// Everything needed to evaluate devices, loaded once per request / tick.
pub struct Snap {
    pub now: i64,
    pub disp_off: i32,
    pub companies: HashMap<i64, Company>,
    pub layers: HashMap<String, (Map<String, Value>, i64)>,
    pub rule_layers: HashMap<String, Map<String, Value>>,
    pub latest_version: String,
    pub latest_by_company: HashMap<i64, String>,
}

impl Snap {
    pub fn load(conn: &Connection, disp_off: i32) -> rusqlite::Result<Snap> {
        let companies = load_companies(conn)?;
        let mut layers = HashMap::new();
        {
            let mut st = conn.prepare("SELECT scope,data,version FROM settings_layers")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))?;
            for row in rows {
                let (scope, data, ver) = row?;
                let m = serde_json::from_str::<Value>(&data).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
                layers.insert(scope, (m, ver));
            }
        }
        let mut rule_layers = HashMap::new();
        {
            let mut st = conn.prepare("SELECT scope,data FROM alert_rule_layers")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (scope, data) = row?;
                let m = serde_json::from_str::<Value>(&data).ok().and_then(|v| v.as_object().cloned()).unwrap_or_default();
                rule_layers.insert(scope, m);
            }
        }
        // "latest" is computed per company so one tenant's devices can't raise alerts for another
        let mut latest = String::new();
        let mut latest_by_company: HashMap<i64, String> = HashMap::new();
        {
            let mut st = conn.prepare("SELECT DISTINCT company_id, app_version FROM devices WHERE app_version != '' AND detached_at IS NULL")?;
            let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
            for row in rows {
                let (c, v) = row?;
                let cur = latest_by_company.entry(c).or_default();
                if cur.is_empty() || version_cmp(&v, cur).is_gt() {
                    *cur = v.clone();
                }
                if latest.is_empty() || version_cmp(&v, &latest).is_gt() {
                    latest = v;
                }
            }
        }
        Ok(Snap { now: now(), disp_off, companies, layers, rule_layers, latest_version: latest, latest_by_company })
    }

    pub fn layer(&self, scope: &str) -> Option<&Map<String, Value>> {
        self.layers.get(scope).map(|(m, _)| m)
    }

    pub fn all_layer(&self) -> Map<String, Value> {
        settings::merged(&settings::defaults(), self.layer("all"))
    }

    pub fn company_eff(&self, company_id: i64) -> Map<String, Value> {
        settings::merged(&self.all_layer(), self.layer(&format!("company:{company_id}")))
    }

    pub fn eff_settings(&self, company_id: i64, device_id: i64) -> Map<String, Value> {
        settings::merged(&self.company_eff(company_id), self.layer(&format!("device:{device_id}")))
    }

    pub fn config_version(&self, company_id: i64, device_id: i64) -> i64 {
        ["all".to_string(), format!("company:{company_id}"), format!("device:{device_id}")]
            .iter()
            .filter_map(|s| self.layers.get(s).map(|(_, v)| *v))
            .max()
            .unwrap_or(0)
    }

    pub fn eff_rules(&self, company_id: Option<i64>) -> Map<String, Value> {
        let mut m = settings::rule_defaults();
        let mut apply = |over: Option<&Map<String, Value>>| {
            if let Some(o) = over {
                for (k, v) in o {
                    m.insert(k.clone(), v.clone());
                }
            }
        };
        apply(self.rule_layers.get("all"));
        if let Some(c) = company_id {
            apply(self.rule_layers.get(&format!("company:{c}")));
        }
        m
    }

    pub fn offset_of(&self, company_id: i64) -> i32 {
        self.companies.get(&company_id).map(|c| c.offset).unwrap_or(self.disp_off)
    }

    pub fn latest_for(&self, company_id: i64) -> &str {
        self.latest_by_company.get(&company_id).map(|s| s.as_str()).unwrap_or("")
    }

    pub fn hm(&self, ts: i64) -> String {
        fmt_hm(ts, self.disp_off)
    }
}

// ------------------------------------------------------------------ devices

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct Dev {
    pub id: i64,
    pub company_id: i64,
    pub key_id: i64,
    pub label: String,
    pub machine_hash: String,
    pub hostname: String,
    pub os: String,
    pub os_family: String,
    pub app_version: String,
    pub enrolled_at: i64,
    pub detached_at: Option<i64>,
    pub last_hb_at: Option<i64>,
    pub last_state: Option<String>,
    pub state_since: Option<i64>,
    pub last_payload: Option<String>,
    pub backlog_mb: Option<f64>,
    pub paused: Option<bool>,
    pub config_version_reported: Option<i64>,
    pub perm_since: Option<String>,
    pub light_since: Option<String>,
    pub lost_logged: bool,
    pub key_status: String,
    pub key_device_id: Option<i64>,
    pub user_name: String,
    pub dept: String,
    pub key_tail: String,
}

pub const DEV_SELECT: &str = "SELECT d.id,d.company_id,d.key_id,d.label,d.machine_hash,d.hostname,d.os,d.os_family,d.app_version,\
 d.enrolled_at,d.detached_at,d.last_hb_at,d.last_state,d.state_since,d.last_payload,d.backlog_mb,d.paused,\
 d.config_version_reported,d.perm_since,d.light_since,d.lost_logged,k.status,k.device_id,k.user_name,k.dept,k.tail \
 FROM devices d JOIN access_keys k ON k.id=d.key_id";

fn dev_row(r: &Row) -> rusqlite::Result<Dev> {
    Ok(Dev {
        id: r.get(0)?,
        company_id: r.get(1)?,
        key_id: r.get(2)?,
        label: r.get(3)?,
        machine_hash: r.get(4)?,
        hostname: r.get(5)?,
        os: r.get(6)?,
        os_family: r.get(7)?,
        app_version: r.get(8)?,
        enrolled_at: r.get(9)?,
        detached_at: r.get(10)?,
        last_hb_at: r.get(11)?,
        last_state: r.get(12)?,
        state_since: r.get(13)?,
        last_payload: r.get(14)?,
        backlog_mb: r.get(15)?,
        paused: r.get::<_, Option<i64>>(16)?.map(|x| x != 0),
        config_version_reported: r.get(17)?,
        perm_since: r.get(18)?,
        light_since: r.get(19)?,
        lost_logged: r.get::<_, i64>(20)? != 0,
        key_status: r.get(21)?,
        key_device_id: r.get(22)?,
        user_name: r.get(23)?,
        dept: r.get(24)?,
        key_tail: r.get(25)?,
    })
}

pub fn load_devices(conn: &Connection, where_sql: &str, p: &[&dyn ToSql]) -> rusqlite::Result<Vec<Dev>> {
    let sql = format!("{DEV_SELECT} WHERE {where_sql} ORDER BY d.label, d.id");
    let mut st = conn.prepare(&sql)?;
    let rows = st.query_map(p, dev_row)?;
    rows.collect()
}

pub fn load_device(conn: &Connection, id: i64) -> rusqlite::Result<Option<Dev>> {
    let sql = format!("{DEV_SELECT} WHERE d.id=?1");
    conn.query_row(&sql, [id], dev_row).optional()
}

// ------------------------------------------------------------------ heartbeat payload

#[derive(Deserialize, Default, Clone, Debug)]
#[serde(default)]
pub struct HbIn {
    pub sent_at: Option<String>,
    pub state: Option<String>,
    pub reason: Option<String>,
    pub app_version: Option<String>,
    pub os: Option<String>,
    pub hostname: Option<String>,
    pub permissions: Option<HashMap<String, bool>>,
    pub autostart: Option<bool>,
    pub password_set: Option<bool>,
    pub paused: Option<bool>,
    pub last_ok: Option<HashMap<String, Option<String>>>,
    pub count_1h: Option<HashMap<String, f64>>,
    pub errors_1h: Option<HashMap<String, f64>>,
    pub backlog_mb: Option<f64>,
    pub config_version: Option<i64>,
    pub events: Option<Vec<ClientEvent>>,
    /// v0.0.7 file backup state (absent from older clients)
    pub file_state: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct ClientEvent {
    pub at: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub detail: Option<String>,
}

impl HbIn {
    pub fn count(&self, k: &str) -> Option<f64> {
        self.count_1h.as_ref().and_then(|m| m.get(k)).copied()
    }
    pub fn last_ok(&self, k: &str) -> Option<i64> {
        self.last_ok.as_ref().and_then(|m| m.get(k)).and_then(|v| v.as_deref()).and_then(parse_rfc3339)
    }
    pub fn errors(&self, prefix: &str) -> Vec<(String, f64)> {
        let mut v: Vec<(String, f64)> = self
            .errors_1h
            .as_ref()
            .map(|m| m.iter().filter(|(k, n)| k.starts_with(prefix) && **n > 0.0).map(|(k, n)| (k.clone(), *n)).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }
}

impl Dev {
    pub fn hb(&self) -> Option<HbIn> {
        self.last_payload.as_deref().and_then(|s| serde_json::from_str(s).ok())
    }
    pub fn json_map(field: &Option<String>) -> Map<String, Value> {
        field.as_deref().and_then(|s| serde_json::from_str::<Value>(s).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default()
    }
}

pub const PERM_NAMES: &[(&str, &str)] = &[("accessibility", "輔助使用"), ("input_monitoring", "輸入監控"), ("screen_recording", "螢幕錄製")];

pub fn perm_name(k: &str) -> String {
    PERM_NAMES.iter().find(|(a, _)| *a == k).map(|(_, b)| b.to_string()).unwrap_or_else(|| k.to_string())
}

// ------------------------------------------------------------------ state

pub struct StateInfo {
    pub state: &'static str,
    pub activity: Option<&'static str>,
    pub off_reason: Option<&'static str>,
    pub since: Option<i64>,
}

pub fn grace_sec(s: &Map<String, Value>) -> i64 {
    get_i64(s, "hb", 1).max(1) * 60 * get_i64(s, "lostAfter", 3).max(1) + 15
}

pub fn device_state(snap: &Snap, dev: &Dev, s: &Map<String, Value>) -> StateInfo {
    let off = |r: &'static str, since: Option<i64>| StateInfo { state: "off", activity: None, off_reason: Some(r), since };
    if dev.detached_at.is_some() {
        return off("unbound", dev.detached_at);
    }
    if dev.key_status == "revoked" {
        return off("key_revoked", dev.last_hb_at);
    }
    if !snap.companies.get(&dev.company_id).map(|c| c.active).unwrap_or(false) {
        return off("company_disabled", dev.last_hb_at);
    }
    let Some(last) = dev.last_hb_at else { return off("never", None) };
    if dev.last_state.as_deref() == Some("shutting_down") {
        return off("shutdown", Some(last));
    }
    if snap.now - last > grace_sec(s) {
        return StateInfo { state: "lost", activity: None, off_reason: None, since: Some(last) };
    }
    let act = if dev.last_state.as_deref() == Some("idle") { "idle" } else { "active" };
    StateInfo { state: "online", activity: Some(act), off_reason: None, since: dev.state_since.or(Some(last)) }
}

// ------------------------------------------------------------------ segments

/// Timeline for [day_start, now]. `points` are heartbeats sorted by time; may include ones before day_start.
pub fn segments(points: &[(i64, String)], day_start: i64, now: i64, g: i64) -> Vec<(i64, i64, &'static str)> {
    let mut raw: Vec<(i64, i64, &'static str)> = Vec::new();
    let st = |s: &str| -> &'static str {
        match s {
            "idle" => "idle",
            "shutting_down" => "off",
            _ => "active",
        }
    };
    // keep only the last point before day_start and everything after
    let first_today = points.iter().position(|(t, _)| *t >= day_start).unwrap_or(points.len());
    let start_idx = first_today.saturating_sub(1);
    let pts: Vec<&(i64, String)> = if first_today == 0 { points.iter().collect() } else { points[start_idx..].iter().collect() };
    if pts.is_empty() {
        return vec![(day_start, now, "off")];
    }
    if pts[0].0 > day_start {
        raw.push((day_start, pts[0].0, "off"));
    }
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let s = if a.1 == "shutting_down" {
            "off"
        } else if b.0 - a.0 <= g {
            if b.1 == "shutting_down" { st(&a.1) } else { st(&b.1) }
        } else {
            "lost"
        };
        raw.push((a.0, b.0, s));
    }
    let last = pts[pts.len() - 1];
    let tail = if last.1 == "shutting_down" {
        "off"
    } else if now - last.0 <= g {
        st(&last.1)
    } else {
        "lost"
    };
    raw.push((last.0, now, tail));
    let n_raw = raw.len();
    let mut out: Vec<(i64, i64, &'static str)> = Vec::new();
    for (i, (a, b, s)) in raw.into_iter().enumerate() {
        let (a, b) = (a.max(day_start), b.min(now));
        // the final segment is the current state: keep it even if it has just started
        let is_tail = i + 1 == n_raw;
        if b < a || (b == a && !(is_tail && out.last().map(|l| l.2 != s).unwrap_or(true))) {
            continue;
        }
        if let Some(l) = out.last_mut() {
            if l.2 == s && l.1 >= a {
                l.1 = b;
                continue;
            }
        }
        out.push((a, b, s));
    }
    if out.is_empty() {
        out.push((day_start, now.max(day_start), "off"));
    }
    out
}

pub fn load_hb_points(conn: &Connection, since: i64, device: Option<i64>) -> rusqlite::Result<HashMap<i64, Vec<(i64, String)>>> {
    let mut m: HashMap<i64, Vec<(i64, String)>> = HashMap::new();
    let (sql, p): (&str, Vec<i64>) = match device {
        Some(d) => ("SELECT device_id,ts,state FROM hb_log WHERE ts>=?1 AND device_id=?2 ORDER BY ts", vec![since, d]),
        None => ("SELECT device_id,ts,state FROM hb_log WHERE ts>=?1 ORDER BY device_id,ts", vec![since]),
    };
    let mut st = conn.prepare(sql)?;
    let rows = st.query_map(rusqlite::params_from_iter(p.iter()), |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?)))?;
    for row in rows {
        let (d, t, s) = row?;
        m.entry(d).or_default().push((t, s));
    }
    Ok(m)
}

// ------------------------------------------------------------------ lights

fn light(status: &str, last_ok: Option<i64>, count: Option<f64>, reason: String) -> Value {
    json!({ "status": status, "last_ok": last_ok, "count": count.map(|c| c.round() as i64), "reason": reason })
}

pub const ITEMS: &[(&str, &str, &str)] = &[
    // (light key, display name, setting key)
    ("shot", "截圖", "screenshots"),
    ("app", "應用識別", "appwin"),
    ("url", "網址", "url"),
];

pub fn lights(snap: &Snap, dev: &Dev, st: &StateInfo, s: &Map<String, Value>, rules: &Map<String, Value>, hb: Option<&HbIn>) -> Map<String, Value> {
    let mut m = Map::new();
    let hb_default = HbIn::default();
    let h = hb.unwrap_or(&hb_default);
    let cnt = |k: &str| h.count(k);
    if st.state != "online" {
        let why = match (st.state, st.off_reason) {
            ("lost", _) => format!("失聯中，沒有新資料（{} 最後一次回報）。", dev.last_hb_at.map(|t| snap.hm(t)).unwrap_or_default()),
            (_, Some("shutdown")) => "已關機或軟體已退出，沒有新資料。".to_string(),
            (_, Some("never")) => "還沒有收到這台電腦的回報。".to_string(),
            (_, Some("key_revoked")) => "金鑰已停用，不再接收資料。".to_string(),
            (_, Some("unbound")) => "已解綁，不再接收資料。".to_string(),
            (_, Some("company_disabled")) => "公司帳號已停用，不再接收資料。".to_string(),
            _ => "沒有資料。".to_string(),
        };
        m.insert("perm".into(), light("idle", dev.last_hb_at, None, why.clone()));
        m.insert("input".into(), light("idle", h.last_ok("input"), cnt("input"), why.clone()));
        m.insert("shot".into(), light("idle", h.last_ok("screenshot"), cnt("screenshot"), why.clone()));
        m.insert("app".into(), light("idle", h.last_ok("app"), cnt("app_switch"), why.clone()));
        m.insert("url".into(), light("idle", h.last_ok("url"), cnt("url"), why.clone()));
        m.insert("file".into(), light("idle", h.last_ok("file"), cnt("file_versions"), why));
        return m;
    }
    // perm
    let perm_since = Dev::json_map(&dev.perm_since);
    match &h.permissions {
        None => {
            m.insert("perm".into(), light("good", dev.last_hb_at, None, "Windows 不需要另外開權限，軟體在執行就能記錄。".into()));
        }
        Some(p) => {
            let mut off: Vec<(String, Option<i64>)> = p
                .iter()
                .filter(|(_, ok)| !**ok)
                .map(|(k, _)| (k.clone(), perm_since.get(k).and_then(|v| v.as_i64())))
                .collect();
            off.sort();
            let total = p.len();
            if off.is_empty() {
                m.insert("perm".into(), light("good", dev.last_hb_at, Some(total as f64), "需要的權限都已開啟。".into()));
            } else {
                let names = off
                    .iter()
                    .map(|(k, since)| match since {
                        Some(t) => format!("「{}」在 {} 被關閉", perm_name(k), snap.hm(*t)),
                        None => format!("「{}」沒有開啟", perm_name(k)),
                    })
                    .collect::<Vec<_>>()
                    .join("、");
                m.insert("perm".into(), light("crit", dev.last_hb_at, Some((total - off.len()) as f64), format!("{names}。")));
            }
        }
    }
    // input
    let input_n = cnt("input").unwrap_or(0.0);
    let input_last = h.last_ok("input");
    if input_n > 0.0 {
        m.insert("input".into(), light("good", input_last, Some(input_n), "有收到鍵盤和滑鼠動作。".into()));
    } else {
        m.insert("input".into(), light("idle", input_last, Some(0.0), "最近 1 小時沒有鍵盤滑鼠動作，人可能不在座位，不算故障。".into()));
    }
    let silent = settings::rule_of(rules, "silent").threshold.unwrap_or(15) * 60;
    let in_use = input_n > 0.0;
    let stale = |x: Option<i64>| -> bool {
        match (input_last, x) {
            (Some(i), Some(t)) => i - t > silent,
            (Some(_), None) => true,
            _ => false,
        }
    };
    for (key, name, skey) in ITEMS {
        let (ok_key, count_key, prefix) = match *key {
            "shot" => ("screenshot", "screenshot", "screenshot_"),
            "app" => ("app", "app_switch", "app_"),
            _ => ("url", "url", "url_"),
        };
        let last = h.last_ok(ok_key);
        let n = cnt(count_key);
        let errs = h.errors(prefix);
        let v = if !get_bool(s, skey) {
            light("idle", last, n, "已在設定中關閉。".into())
        } else if !in_use {
            let why = match *key {
                "shot" => "沒有操作就不截圖，屬於正常。",
                "app" => "這段時間沒有操作電腦。",
                _ => "這段時間沒有操作電腦。",
            };
            light("idle", last, n, why.into())
        } else {
            let nn = n.unwrap_or(0.0);
            let browser = cnt("browser_min").unwrap_or(0.0);
            let suffix = if errs.is_empty() { String::new() } else { format!("軟體回報{}。", err_text(&errs)) };
            match *key {
                "shot" => {
                    if nn <= 0.0 {
                        light("crit", last, n, format!("最近 1 小時鍵盤滑鼠有動作（{} 次），卻沒有任何截圖。{suffix}", input_n as i64))
                    } else if stale(last) {
                        light("crit", last, n, format!("{} 之後鍵盤滑鼠一直有動作，卻沒有任何截圖。{suffix}", last.map(|t| snap.hm(t)).unwrap_or_default()))
                    } else if !errs.is_empty() {
                        light("warn", last, n, format!("有截到圖，但{suffix}"))
                    } else {
                        light("good", last, n, "有操作時都有截到圖。".into())
                    }
                }
                "app" => {
                    if last.is_none() || stale(last) {
                        let since = last.map(|t| format!("{} 之後", snap.hm(t))).unwrap_or_else(|| "最近".into());
                        light("crit", last, n, format!("{since}一直有操作，卻讀不到應用程式名稱和視窗標題。{suffix}"))
                    } else if !errs.is_empty() {
                        light("warn", last, n, format!("有些切換讀不到名稱或標題：{suffix}"))
                    } else {
                        light("good", last, n, "每次切換都讀到應用程式名稱和視窗標題。".into())
                    }
                }
                _ => {
                    if browser < 5.0 && nn <= 0.0 {
                        light("idle", last, n, "這段時間沒有使用瀏覽器。".into())
                    } else if nn <= 0.0 {
                        light("crit", last, n, format!("最近 1 小時用了瀏覽器約 {} 分鐘，卻沒有記到任何網址。{suffix}", browser as i64))
                    } else if browser >= silent as f64 / 60.0 && stale(last) {
                        light("crit", last, n, format!("{} 之後一直在用瀏覽器，卻沒有記到網址。{suffix}", last.map(|t| snap.hm(t)).unwrap_or_default()))
                    } else if !errs.is_empty() || (browser >= 10.0 && nn < browser / 5.0) {
                        light("warn", last, n, format!("最近 1 小時用了瀏覽器約 {} 分鐘，只記到 {} 筆網址；可能是瀏覽器更新後讀不到網址列。{suffix}", browser as i64, nn as i64))
                    } else {
                        light("good", last, n, "用瀏覽器時都有記到網址。".into())
                    }
                }
            }
        };
        let _ = name;
        m.insert((*key).into(), v);
    }
    m.insert("file".into(), file_light(s, h));
    m
}

/// 「screenshot_capture_failed」23 次、…
fn err_text(errs: &[(String, f64)]) -> String {
    errs.iter().map(|(k, n)| format!("「{k}」{} 次", *n as i64)).collect::<Vec<_>>().join("、")
}

/// The sixth light `file` (v0.0.7 file backup) for an online device.
fn file_light(s: &Map<String, Value>, h: &HbIn) -> Value {
    let last = h.last_ok("file");
    let n = h.count("file_versions");
    let l = |status: &str, reason: String| light(status, last, n, reason);
    if !files_on(s) {
        return l("idle", "已在設定中關閉。".into());
    }
    let Some(state) = h.file_state.as_deref() else {
        return l("warn", "軟體版本太舊，不支援文件備份。請更新到 0.0.7 以上。".into());
    };
    match state {
        "off" => l("warn", "設定尚未套用：後台已開啟文件備份，這台電腦還沒開始。".into()),
        "paused" => l("idle", "錄製已暫停，文件備份也一起暫停。".into()),
        "waiting_consent" => l("warn", "等待員工同意文件備份。員工同意之前不會備份。".into()),
        "scanning" => l("good", "正在盤點文件，盤點完就開始備份。".into()),
        "service_stopped" => l("crit", "文件備份服務沒有在執行。請使用者在軟體設定頁按「重新啟動服務」。".into()),
        "service_missing" => l("crit", "文件備份服務未安裝。請有電腦管理員權限的人在軟體設定頁按「安裝服務」。".into()),
        "no_permission" => l("crit", "缺少「完全磁碟取用權限」（Mac）。請使用者到「系統設定 → 隱私權與安全性」開啟。".into()),
        "disk_full" => l("crit", "本機空間已滿，只記錄存檔事件，不存文件內容。".into()),
        "running" => {
            let versions = n.unwrap_or(0.0) as i64;
            let done = match h.count("file_saves") {
                Some(saves) => format!("最近 1 小時存檔 {} 次，備份 {versions} 個版本", saves as i64),
                None => format!("最近 1 小時備份 {versions} 個版本"),
            };
            let errs = h.errors("file_");
            if errs.is_empty() {
                l("good", format!("{done}。"))
            } else {
                l("warn", format!("{done}，但軟體回報{}。", err_text(&errs)))
            }
        }
        other => {
            let shown: String = other.chars().filter(|c| !c.is_control()).take(32).collect();
            l("warn", format!("軟體回報了不認得的文件備份狀態「{shown}」。"))
        }
    }
}

/// Effective `files` setting (default off).
pub fn files_on(s: &Map<String, Value>) -> bool {
    s.get("files").and_then(|v| v.as_bool()).unwrap_or(false)
}

// ------------------------------------------------------------------ uploads stats

#[derive(Default, Clone, Copy)]
pub struct UpStats {
    pub today: i64,
    pub avg7: i64,
    pub last_at: Option<i64>,
}

pub fn upload_stats(conn: &Connection, snap: &Snap) -> rusqlite::Result<HashMap<i64, UpStats>> {
    let today0 = day_start(snap.now, snap.disp_off);
    let from = today0 - 7 * 86400;
    let mut per: HashMap<i64, HashMap<i64, i64>> = HashMap::new();
    {
        let mut st = conn.prepare("SELECT device_id,completed_at,size FROM uploads WHERE status='complete' AND completed_at>=?1")?;
        let rows = st.query_map([from], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))?;
        for row in rows {
            let (d, t, sz) = row?;
            let day = (t - from).div_euclid(86400);
            *per.entry(d).or_default().entry(day).or_default() += sz;
        }
    }
    let mut out: HashMap<i64, UpStats> = HashMap::new();
    for (d, days) in per {
        let today = days.get(&7).copied().unwrap_or(0);
        let prev: Vec<i64> = (0..7).filter_map(|i| days.get(&i).copied()).filter(|x| *x > 0).collect();
        let avg7 = if prev.is_empty() { 0 } else { prev.iter().sum::<i64>() / prev.len() as i64 };
        out.insert(d, UpStats { today, avg7, last_at: None });
    }
    let mut st = conn.prepare("SELECT device_id,MAX(completed_at) FROM uploads WHERE status='complete' GROUP BY device_id")?;
    let rows = st.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, Option<i64>>(1)?)))?;
    for row in rows {
        let (d, t) = row?;
        out.entry(d).or_default().last_at = t;
    }
    Ok(out)
}

pub fn next_upload_at(s: &Map<String, Value>, company_off: i32, now: i64) -> Option<i64> {
    let ticks = settings::upload_ticks(s);
    let first = *ticks.first()?;
    let d0 = day_start(now, company_off);
    let m = local_minute(now, company_off);
    match ticks.iter().find(|t| **t > m) {
        Some(t) => Some(d0 + t * 60),
        None => Some(d0 + 86400 + first * 60),
    }
}

// ------------------------------------------------------------------ summary

pub struct Ctx<'a> {
    pub snap: &'a Snap,
    pub ups: &'a HashMap<i64, UpStats>,
    pub hbs: &'a HashMap<i64, Vec<(i64, String)>>,
}

impl<'a> Ctx<'a> {
    pub fn hb_since(snap: &Snap) -> i64 {
        day_start(snap.now, snap.disp_off) - 4 * 3600
    }
}

pub fn summary(ctx: &Ctx, dev: &Dev) -> Value {
    let snap = ctx.snap;
    let s = snap.eff_settings(dev.company_id, dev.id);
    let rules = snap.eff_rules(Some(dev.company_id));
    let st = device_state(snap, dev, &s);
    let hb = dev.hb();
    let lights = lights(snap, dev, &st, &s, &rules, hb.as_ref());
    let g = grace_sec(&s);
    let empty = Vec::new();
    let pts = ctx.hbs.get(&dev.id).unwrap_or(&empty);
    let segs: Vec<Value> = segments(pts, day_start(snap.now, snap.disp_off), snap.now, g).into_iter().map(|(a, b, s)| json!([a, b, s])).collect();
    let up = ctx.ups.get(&dev.id).copied().unwrap_or_default();
    let backlog_thr = settings::rule_of(&rules, "backlog").threshold.unwrap_or(500);
    let backlog_on = settings::rule_of(&rules, "backlog").on;
    let latest = snap.latest_for(dev.company_id);
    let old_version = !dev.app_version.is_empty() && !latest.is_empty() && version_cmp(&dev.app_version, latest).is_lt();
    let bad_light = lights.values().any(|l| matches!(l.get("status").and_then(|x| x.as_str()), Some("crit") | Some("warn")));
    let over = backlog_on && dev.backlog_mb.map(|b| b > backlog_thr as f64).unwrap_or(false);
    let detached_or_dead = matches!(st.off_reason, Some("unbound") | Some("key_revoked") | Some("company_disabled"));
    let needs = !detached_or_dead && (st.state == "lost" || bad_light || old_version || over);
    let next = if st.state == "online" { next_upload_at(&s, snap.offset_of(dev.company_id), snap.now) } else { None };
    json!({
        "id": dev.id, "label": dev.label, "company_id": dev.company_id, "user_name": dev.user_name, "dept": dev.dept,
        "os": dev.os, "os_family": dev.os_family, "hostname": dev.hostname, "app_version": dev.app_version,
        "state": st.state, "activity": st.activity, "off_reason": st.off_reason, "state_since": st.since,
        "last_heartbeat_at": dev.last_hb_at, "paused": dev.paused.unwrap_or(false),
        "backlog_mb": dev.backlog_mb, "backlog_threshold_mb": backlog_thr,
        "today_bytes": up.today, "avg7_bytes": up.avg7, "last_upload_at": up.last_at, "next_upload_at": next,
        "lights": lights, "segments": segs, "needs_attention": needs,
    })
}

// ------------------------------------------------------------------ alerts

struct Want {
    rule: &'static str,
    item: Option<String>,
    sev: String,
    title: String,
    body: String,
    since: i64,
}

fn item_name(k: &str) -> &'static str {
    match k {
        "shot" => "截圖",
        "app" => "應用識別",
        "url" => "網址",
        "perm" => "權限",
        "file" => "文件",
        _ => "鍵鼠",
    }
}

/// Re-evaluate one device: light history, lost event, alerts. Call with the DB lock held.
pub fn evaluate(conn: &Connection, snap: &Snap, dev: &Dev) -> rusqlite::Result<()> {
    let now = snap.now;
    let s = snap.eff_settings(dev.company_id, dev.id);
    let rules = snap.eff_rules(Some(dev.company_id));
    let st = device_state(snap, dev, &s);
    let hb = dev.hb();
    let lights = lights(snap, dev, &st, &s, &rules, hb.as_ref());

    // light history (status + since) and crit transition events
    let mut since_map = Dev::json_map(&dev.light_since);
    let mut changed = false;
    for (k, l) in &lights {
        let status = l.get("status").and_then(|x| x.as_str()).unwrap_or("idle");
        let prev = since_map.get(k).and_then(|v| v.get(0)).and_then(|x| x.as_str()).unwrap_or("").to_string();
        if prev != status {
            since_map.insert(k.clone(), json!([status, now]));
            changed = true;
            if st.state == "online" && status == "crit" && k != "perm" && !prev.is_empty() {
                let reason = l.get("reason").and_then(|x| x.as_str()).unwrap_or("");
                add_event(conn, now, "error", &format!("{}異常", item_name(k)), reason, Some(dev.id), Some(dev.company_id), None)?;
            }
        }
    }
    if changed {
        conn.execute("UPDATE devices SET light_since=?1 WHERE id=?2", params![Value::Object(since_map.clone()).to_string(), dev.id])?;
    }
    let status_since = |k: &str| -> (String, i64) {
        let v = since_map.get(k);
        (
            v.and_then(|x| x.get(0)).and_then(|x| x.as_str()).unwrap_or("idle").to_string(),
            v.and_then(|x| x.get(1)).and_then(|x| x.as_i64()).unwrap_or(now),
        )
    };

    // lost event (once per outage)
    if st.state == "lost" && !dev.lost_logged {
        if let Some(t) = dev.last_hb_at {
            add_event(conn, t, "lost", "失聯", &format!("{} 最後一次心跳；之後沒有心跳，也沒有關機通知", snap.hm(t)), Some(dev.id), Some(dev.company_id), None)?;
        }
        conn.execute("UPDATE devices SET lost_logged=1 WHERE id=?1", [dev.id])?;
    }

    // desired alerts
    let mut wants: Vec<Want> = Vec::new();
    let dead = matches!(st.off_reason, Some("unbound") | Some("key_revoked") | Some("company_disabled"));
    if !dead {
        let r = settings::rule_of(&rules, "lost");
        if r.on && st.state == "lost" {
            let last = dev.last_hb_at.unwrap_or(now);
            if now - last >= r.threshold.unwrap_or(30) * 60 {
                wants.push(Want {
                    rule: "lost", item: None, sev: "crit".into(), title: "失聯".into(),
                    body: format!("{} 之後沒有心跳，也沒有收到「我要關機了」的通知。可能是當機、被強制結束或網路中斷，建議請現場人員看一下這台電腦。", snap.hm(last)),
                    since: last,
                });
            }
        }
        let r = settings::rule_of(&rules, "perm");
        if r.on && st.state == "online" {
            if let Some(p) = hb.as_ref().and_then(|h| h.permissions.as_ref()) {
                let mut off: Vec<&String> = p.iter().filter(|(_, ok)| !**ok).map(|(k, _)| k).collect();
                off.sort();
                if !off.is_empty() {
                    let names = off.iter().map(|k| format!("「{}」", perm_name(k))).collect::<Vec<_>>().join("、");
                    let ps = Dev::json_map(&dev.perm_since);
                    let since = off.iter().filter_map(|k| ps.get(*k).and_then(|v| v.as_i64())).min().unwrap_or(now);
                    wants.push(Want {
                        rule: "perm", item: None, sev: "crit".into(), title: format!("{names}權限被關閉"),
                        body: format!("{} 起沒有{names}權限，相關項目記錄不到。請使用者到「系統設定 → 隱私權與安全性」重新開啟。", snap.hm(since)),
                        since,
                    });
                }
            }
        }
        let r = settings::rule_of(&rules, "silent");
        if r.on && st.state == "online" {
            let thr = r.threshold.unwrap_or(15) * 60;
            for (k, name, _) in ITEMS {
                let (status, since) = status_since(k);
                if (status == "crit" || status == "warn") && now - since >= thr {
                    let reason = lights.get(*k).and_then(|l| l.get("reason")).and_then(|x| x.as_str()).unwrap_or("").to_string();
                    let title = if status == "crit" { format!("{name}沒記到") } else { format!("{name}偏少") };
                    wants.push(Want { rule: "silent", item: Some(k.to_string()), sev: status.clone(), title, body: format!("{reason}可以先按「重新做一次功能檢查」，不行再請使用者重開軟體。"), since });
                }
            }
        }
        let r = settings::rule_of(&rules, "backlog");
        if r.on {
            let thr = r.threshold.unwrap_or(500) as f64;
            if let Some(b) = dev.backlog_mb {
                if b > thr {
                    wants.push(Want {
                        rule: "backlog", item: None, sev: "warn".into(), title: format!("待上傳積壓 {} MB", b.round() as i64),
                        body: format!("還在電腦上、等著上傳的資料超過 {} MB。如果常常超過，可以調高門檻、增加上傳時段或提高上傳速度上限。", thr as i64),
                        since: dev.last_hb_at.unwrap_or(now),
                    });
                }
            }
        }
        let r = settings::rule_of(&rules, "quit");
        if r.on && dev.last_state.as_deref() == Some("shutting_down") && hb.as_ref().and_then(|h| h.reason.as_deref()) == Some("password_quit") {
            let t = dev.last_hb_at.unwrap_or(now);
            wants.push(Want { rule: "quit", item: None, sev: "warn".into(), title: "有人用密碼退出軟體".into(), body: format!("{} 有人輸入密碼退出了軟體，之後不會記錄，直到軟體重新開啟。", snap.hm(t)), since: t });
        }
        let r = settings::rule_of(&rules, "version");
        let latest = snap.latest_for(dev.company_id);
        if r.on && !dev.app_version.is_empty() && !latest.is_empty() && version_cmp(&dev.app_version, latest).is_lt() {
            wants.push(Want {
                rule: "version", item: None, sev: "warn".into(), title: format!("版本落後（{}）", dev.app_version),
                body: format!("同公司其他電腦已經在用 {}，這台還在用 {}。", latest, dev.app_version),
                since: dev.last_hb_at.unwrap_or(now),
            });
        }
        let r = settings::rule_of(&rules, "noboot");
        if r.on && dev.key_status == "bound" {
            let off = snap.offset_of(dev.company_id);
            let d0 = day_start(now, off);
            if weekday(now, off) < 5 && local_minute(now, off) >= 1080 && dev.last_hb_at.map(|t| t < d0).unwrap_or(true) {
                wants.push(Want { rule: "noboot", item: None, sev: "warn".into(), title: "今天整天沒開機".into(), body: "到當地 18:00 都沒有收到這台電腦的回報。".into(), since: d0 + 1080 * 60 });
            }
        }
    }

    // reconcile with open alerts
    let open: Vec<(i64, String, Option<String>, String)> = {
        let mut q = conn.prepare("SELECT id,rule,item,severity FROM alerts WHERE device_id=?1 AND open=1")?;
        let rows = q.query_map([dev.id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let hm = snap.hm(now);
    for (id, rule, item, _) in &open {
        if let Some(w) = wants.iter().find(|w| w.rule == rule && &w.item == item) {
            conn.execute("UPDATE alerts SET severity=?1,title=?2,body=?3 WHERE id=?4", params![w.sev, w.title, w.body, id])?;
            continue;
        }
        let rule_on = settings::rule_of(&rules, rule).on;
        let reason = if !rule_on {
            "規則已關閉，自動結束".to_string()
        } else if dead {
            match st.off_reason {
                Some("unbound") => "已解綁，自動結束".into(),
                Some("key_revoked") => "金鑰已停用，自動結束".into(),
                _ => "公司帳號已停用，自動結束".into(),
            }
        } else {
            match rule.as_str() {
                "lost" if st.state == "online" => format!("{hm} 自動恢復"),
                "lost" => format!("{hm} 收到關機通知，自動結束"),
                "perm" if st.state == "online" => format!("{hm} 權限已恢復"),
                "silent" if st.state == "online" => format!("{hm} 已恢復正常"),
                "perm" | "silent" => "電腦不在線，自動結束".into(),
                "backlog" => format!("{hm} 積壓已降到門檻以下"),
                "quit" => format!("{hm} 軟體重新開啟，自動結束"),
                "version" => format!("已更新到 {}", dev.app_version),
                "noboot" if dev.last_hb_at.map(|t| t >= day_start(now, snap.offset_of(dev.company_id))).unwrap_or(false) => format!("{hm} 已開機"),
                _ => "自動結束".into(),
            }
        };
        conn.execute("UPDATE alerts SET open=0,closed_at=?1,closed_reason=?2 WHERE id=?3", params![now, reason, id])?;
    }
    // manual "標為已處理" suppresses an alert until its condition clears once
    let suppressed: Vec<(String, String)> = {
        let mut q = conn.prepare("SELECT rule,item FROM alert_suppress WHERE device_id=?1")?;
        let rows = q.query_map([dev.id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (rule, item) in &suppressed {
        if !wants.iter().any(|w| w.rule == rule && w.item.clone().unwrap_or_default() == *item) {
            conn.execute("DELETE FROM alert_suppress WHERE device_id=?1 AND rule=?2 AND item=?3", params![dev.id, rule, item])?;
        }
    }
    for w in wants {
        if open.iter().any(|(_, rule, item, _)| rule == w.rule && *item == w.item) {
            continue;
        }
        if suppressed.iter().any(|(rule, item)| rule == w.rule && *item == w.item.clone().unwrap_or_default()) {
            continue;
        }
        conn.execute(
            "INSERT INTO alerts(device_id,company_id,rule,item,severity,title,body,since,opened_at,open) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,1)",
            params![dev.id, dev.company_id, w.rule, w.item, w.sev, w.title, w.body, w.since, now],
        )?;
        let sev = if w.sev == "crit" { "告警（嚴重）" } else { "告警（注意）" };
        add_event(conn, now, "alert", sev, &w.title, Some(dev.id), Some(dev.company_id), None)?;
    }
    Ok(())
}

/// Evaluate every attached device. Used by the background loop.
pub fn evaluate_all(conn: &Connection, disp_off: i32) -> rusqlite::Result<()> {
    let snap = Snap::load(conn, disp_off)?;
    let devs = load_devices(conn, "d.detached_at IS NULL OR EXISTS (SELECT 1 FROM alerts a WHERE a.device_id=d.id AND a.open=1)", &[])?;
    for d in &devs {
        evaluate(conn, &snap, d)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn segs_basic() {
        let d0 = 1_000_000 * 86400;
        let g = 195;
        // on at 8:00, heartbeats every minute until 9:00 then gone
        let mut pts = Vec::new();
        for i in 0..=60 {
            pts.push((d0 + 8 * 3600 + i * 60, "active".to_string()));
        }
        let now = d0 + 10 * 3600;
        let s = segments(&pts, d0, now, g);
        assert_eq!(s[0], (d0, d0 + 8 * 3600, "off"));
        assert_eq!(s[1], (d0 + 8 * 3600, d0 + 9 * 3600, "active"));
        assert_eq!(s[2], (d0 + 9 * 3600, now, "lost"));
        // proper shutdown
        pts.push((d0 + 9 * 3600 + 30, "shutting_down".to_string()));
        let s = segments(&pts, d0, now, g);
        assert_eq!(s.last().unwrap().2, "off");
        assert_eq!(s.len(), 3);
    }
    fn test_snap() -> Snap {
        let mut companies = HashMap::new();
        companies.insert(
            1,
            Company { id: 1, name: "A".into(), region: "TW".into(), prefix: "TW".into(), offset: 480, active: true, contact_name: String::new(), contact_email: String::new(), created_at: 0 },
        );
        Snap { now: 1_800_000_000, disp_off: 480, companies, layers: HashMap::new(), rule_layers: HashMap::new(), latest_version: "0.0.7".into(), latest_by_company: HashMap::new() }
    }

    fn test_dev(snap: &Snap, payload: &Value, state: &str) -> Dev {
        Dev {
            id: 7, company_id: 1, key_id: 3, label: "TW-01".into(), machine_hash: "ab".into(), hostname: "H".into(), os: "Windows 11".into(),
            os_family: "windows".into(), app_version: "0.0.7".into(), enrolled_at: 0, detached_at: None, last_hb_at: Some(snap.now - 5),
            last_state: Some(state.into()), state_since: Some(snap.now - 5), last_payload: Some(payload.to_string()), backlog_mb: Some(0.0),
            paused: Some(false), config_version_reported: None, perm_since: None, light_since: None, lost_logged: false, key_status: "bound".into(),
            key_device_id: Some(7), user_name: "U".into(), dept: "D".into(), key_tail: "ABCD".into(),
        }
    }

    /// (file light, needs_attention) for a heartbeat with `extra` merged in and the `files` setting `on`.
    fn file_case(on: bool, extra: Value, state: &str) -> (Value, bool) {
        let mut snap = test_snap();
        if on {
            snap.layers.insert("company:1".into(), (json!({"files": true}).as_object().cloned().unwrap(), 5));
        }
        let t = |ago: i64| chrono::DateTime::from_timestamp(snap.now - ago, 0).unwrap().to_rfc3339();
        let mut hb = json!({
            "state": state, "app_version": "0.0.7",
            "last_ok": { "input": t(5), "screenshot": t(5), "app": t(5), "url": t(5), "file": t(120) },
            "count_1h": { "input": 1284, "screenshot": 96, "app_switch": 31, "url": 58, "browser_min": 22, "file_saves": 9, "file_versions": 4 },
            "errors_1h": {}
        });
        for (k, v) in extra.as_object().unwrap() {
            if v.is_null() {
                hb.as_object_mut().unwrap().remove(k);
            } else {
                hb[k] = v.clone();
            }
        }
        let dev = test_dev(&snap, &hb, state);
        let ups = HashMap::new();
        let hbs = HashMap::new();
        let ctx = Ctx { snap: &snap, ups: &ups, hbs: &hbs };
        let sum = summary(&ctx, &dev);
        (sum["lights"]["file"].clone(), sum["needs_attention"].as_bool().unwrap())
    }

    #[test]
    fn file_light() {
        let st = |l: &Value| l["status"].as_str().unwrap().to_string();
        let why = |l: &Value| l["reason"].as_str().unwrap().to_string();
        // setting off (default) -> idle, whatever the client says
        let (l, need) = file_case(false, json!({"file_state": "running"}), "active");
        assert_eq!((st(&l).as_str(), need), ("idle", false));
        assert!(why(&l).contains("已在設定中關閉"));
        let (l, _) = file_case(false, json!({}), "active");
        assert_eq!(st(&l), "idle");
        // setting on, old client without file_state -> warn
        let (l, need) = file_case(true, json!({}), "active");
        assert_eq!((st(&l).as_str(), need), ("warn", true));
        assert!(why(&l).contains("軟體版本太舊，不支援文件備份"));
        let (l, _) = file_case(true, json!({"file_state": null}), "active");
        assert_eq!(st(&l), "warn");
        // every state
        for (state, want, text) in [
            ("off", "warn", "設定尚未套用"),
            ("paused", "idle", "錄製已暫停"),
            ("waiting_consent", "warn", "等待員工同意文件備份"),
            ("scanning", "good", "正在盤點文件"),
            ("service_stopped", "crit", "文件備份服務沒有在執行"),
            ("service_missing", "crit", "文件備份服務未安裝"),
            ("no_permission", "crit", "缺少「完全磁碟取用權限」（Mac）"),
            ("disk_full", "crit", "本機空間已滿，只記錄存檔事件"),
            ("running", "good", "備份 4 個版本"),
            ("standby", "warn", "不認得的文件備份狀態「standby」"),
        ] {
            let (l, need) = file_case(true, json!({ "file_state": state }), "active");
            assert_eq!(st(&l), want, "{state}: {l}");
            assert!(why(&l).contains(text), "{state}: {l}");
            assert_eq!(need, want == "warn" || want == "crit", "{state}: needs_attention");
            assert_eq!(l["count"], json!(4), "{state}");
            assert_eq!(l["last_ok"], json!(test_snap().now - 120), "{state}");
        }
        // running with file_* errors -> warn naming them; other prefixes don't count
        let (l, need) = file_case(true, json!({"file_state": "running", "errors_1h": {"file_copy_failed": 3, "file_locked": 1, "screenshot_x": 0}}), "active");
        assert_eq!((st(&l).as_str(), need), ("warn", true));
        assert!(why(&l).contains("「file_copy_failed」3 次") && why(&l).contains("「file_locked」1 次"), "{l}");
        let (l, _) = file_case(true, json!({"file_state": "running", "errors_1h": {"url_x": 2, "file_locked": 0}}), "active");
        assert_eq!(st(&l), "good");
        // running without counts -> good with 0 / null
        let (l, _) = file_case(true, json!({"file_state": "running", "count_1h": {"input": 5, "screenshot": 5, "app_switch": 1, "url": 5, "browser_min": 22}}), "active");
        assert_eq!(st(&l), "good");
        assert!(l["count"].is_null());
        assert!(why(&l).contains("備份 0 個版本"), "{l}");
        // idle (no keyboard) does not change the file light
        let (l, _) = file_case(true, json!({"file_state": "service_stopped"}), "idle");
        assert_eq!(st(&l), "crit");
        // device off -> idle, values from the last heartbeat
        let (l, need) = file_case(true, json!({"file_state": "service_stopped"}), "shutting_down");
        assert_eq!((st(&l).as_str(), need), ("idle", false));
        assert_eq!(l["count"], json!(4));
    }

    #[test]
    fn heartbeat_parses_file_fields() {
        let h: HbIn = serde_json::from_value(json!({
            "state": "active", "file_state": "running",
            "last_ok": { "file": "2026-12-16T10:32:00+08:00" },
            "count_1h": { "file_saves": 12, "file_versions": 7 },
            "errors_1h": { "file_copy_failed": 2, "file_locked": 1 }
        }))
        .unwrap();
        assert_eq!(h.file_state.as_deref(), Some("running"));
        assert_eq!(h.last_ok("file"), parse_rfc3339("2026-12-16T02:32:00Z"));
        assert_eq!(h.count("file_versions"), Some(7.0));
        assert_eq!(h.errors("file_").len(), 2);
        // old clients simply omit the fields
        let h: HbIn = serde_json::from_value(json!({"state": "active"})).unwrap();
        assert!(h.file_state.is_none());
        // wrong type is a bad request (like every other field)
        assert!(serde_json::from_value::<HbIn>(json!({"state": "active", "file_state": 5})).is_err());
    }

    #[test]
    fn segs_yesterday() {
        let d0 = 1_000_000 * 86400;
        let pts = vec![(d0 - 30, "idle".to_string()), (d0 + 30, "idle".to_string())];
        let s = segments(&pts, d0, d0 + 60, 195);
        assert_eq!(s, vec![(d0, d0 + 60, "idle")]);
        let s = segments(&[], d0, d0 + 60, 195);
        assert_eq!(s, vec![(d0, d0 + 60, "off")]);
    }
}
