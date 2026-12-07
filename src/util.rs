//! Small shared helpers: API errors, time, random tokens, keys.
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Datelike, FixedOffset, TimeZone, Timelike, Utc};
use rand::Rng;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;

#[derive(Debug)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: &'static str,
    pub message: String,
    pub extra: Option<Value>,
}

impl ApiError {
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        ApiError { status, code, message: message.into(), extra: None }
    }
    pub fn bad(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", message)
    }
    pub fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", "找不到這筆資料")
    }
    pub fn forbidden() -> Self {
        Self::new(StatusCode::FORBIDDEN, "forbidden", "沒有權限")
    }
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }
    pub fn internal(e: impl std::fmt::Display) -> Self {
        tracing::error!("internal error: {e}");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal", "伺服器內部錯誤")
    }
    pub fn with(mut self, extra: Value) -> Self {
        self.extra = Some(extra);
        self
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut body = json!({ "error": self.code, "message": self.message });
        if let (Some(Value::Object(extra)), Some(obj)) = (self.extra, body.as_object_mut()) {
            for (k, v) in extra {
                obj.insert(k, v);
            }
        }
        (self.status, Json(body)).into_response()
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        ApiError::internal(e)
    }
}
impl From<std::io::Error> for ApiError {
    fn from(e: std::io::Error) -> Self {
        ApiError::internal(e)
    }
}
impl From<tokio::task::JoinError> for ApiError {
    fn from(e: tokio::task::JoinError) -> Self {
        ApiError::internal(e)
    }
}

pub type ApiResult<T> = Result<T, ApiError>;

pub fn now() -> i64 {
    Utc::now().timestamp()
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Random URL-safe token with `bytes` bytes of entropy.
pub fn random_token(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill(&mut buf[..]);
    data_encoding::BASE64URL_NOPAD.encode(&buf)
}

pub fn random_hex(bytes: usize) -> String {
    let mut buf = vec![0u8; bytes];
    rand::thread_rng().fill(&mut buf[..]);
    hex::encode(buf)
}

pub const KEY_ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// New 16-character key (unformatted).
pub fn generate_key() -> String {
    let mut rng = rand::thread_rng();
    (0..16).map(|_| KEY_ALPHABET[rng.gen_range(0..KEY_ALPHABET.len())] as char).collect()
}

pub fn format_key(k: &str) -> String {
    k.as_bytes().chunks(4).map(|c| String::from_utf8_lossy(c).to_string()).collect::<Vec<_>>().join("-")
}

/// Uppercase, strip dashes/spaces, check alphabet and length.
pub fn normalize_key(input: &str) -> Option<String> {
    let k: String = input.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_uppercase();
    if k.len() == 16 && k.bytes().all(|b| KEY_ALPHABET.contains(&b)) {
        Some(k)
    } else {
        None
    }
}

pub fn key_hash(normalized: &str) -> String {
    sha256_hex(normalized.as_bytes())
}

/// One-time password: letters and digits without look-alikes.
pub fn random_password() -> String {
    const A: &[u8] = b"abcdefghjkmnpqrstuvwxyzABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut rng = rand::thread_rng();
    (0..16).map(|_| A[rng.gen_range(0..A.len())] as char).collect()
}

pub fn offset(min: i32) -> FixedOffset {
    FixedOffset::east_opt(min * 60).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
}

/// Unix time of local midnight (for the day containing `ts`) in a fixed offset.
pub fn day_start(ts: i64, offset_min: i32) -> i64 {
    let off = offset_min as i64 * 60;
    (ts + off).div_euclid(86400) * 86400 - off
}

pub fn hour_start(ts: i64, offset_min: i32) -> i64 {
    let off = offset_min as i64 * 60;
    (ts + off).div_euclid(3600) * 3600 - off
}

/// Minutes since local midnight.
pub fn local_minute(ts: i64, offset_min: i32) -> i64 {
    (ts - day_start(ts, offset_min)) / 60
}

pub fn fmt_hm(ts: i64, offset_min: i32) -> String {
    match offset(offset_min).timestamp_opt(ts, 0).single() {
        Some(t) => format!("{:02}:{:02}", t.hour(), t.minute()),
        None => "--:--".into(),
    }
}

#[allow(dead_code)]
pub fn fmt_date(ts: i64, offset_min: i32) -> String {
    match offset(offset_min).timestamp_opt(ts, 0).single() {
        Some(t) => format!("{:04}-{:02}-{:02}", t.year(), t.month(), t.day()),
        None => "".into(),
    }
}

/// 0 = Monday … 6 = Sunday
pub fn weekday(ts: i64, offset_min: i32) -> u32 {
    offset(offset_min).timestamp_opt(ts, 0).single().map(|t| t.weekday().num_days_from_monday()).unwrap_or(0)
}

pub fn rfc3339_utc(ts: i64) -> String {
    Utc.timestamp_opt(ts, 0).single().map(|t| t.format("%Y-%m-%dT%H:%M:%SZ").to_string()).unwrap_or_default()
}

pub fn parse_rfc3339(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp())
}

/// Compare dotted versions numerically ("0.0.10" > "0.0.9"); non-numeric parts compare as 0.
pub fn version_cmp(a: &str, b: &str) -> Ordering {
    let parse = |s: &str| -> Vec<u64> {
        s.trim().trim_start_matches('v').split(['.', '-', '+']).take(3).map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (pa, pb) = (parse(a), parse(b));
    for i in 0..3 {
        let x = pa.get(i).copied().unwrap_or(0);
        let y = pb.get(i).copied().unwrap_or(0);
        match x.cmp(&y) {
            Ordering::Equal => continue,
            o => return o,
        }
    }
    Ordering::Equal
}

/// Accept only plain version strings ("0.0.6", "1.2.3-beta"); anything else is dropped.
pub fn clean_version(v: &str) -> String {
    let v = v.trim();
    if !v.is_empty() && v.len() <= 32 && v.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')) {
        v.to_string()
    } else {
        String::new()
    }
}

/// Rate-limit key for a client address (IPv6 grouped by /64).
pub fn ip_key(ip: std::net::IpAddr) -> String {
    match ip {
        std::net::IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return v4.to_string();
            }
            let s = v6.segments();
            format!("{:x}:{:x}:{:x}:{:x}::/64", s[0], s[1], s[2], s[3])
        }
        v4 => v4.to_string(),
    }
}

pub fn fmt_mb(bytes: i64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.2} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{:.0} MB", mb)
    } else {
        format!("{:.1} MB", mb)
    }
}

pub fn valid_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| if i == 4 || i == 7 { *c == b'-' } else { c.is_ascii_digit() })
        && chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

pub fn valid_package_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 64 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keys() {
        let k = generate_key();
        assert_eq!(k.len(), 16);
        let f = format_key(&k);
        assert_eq!(f.len(), 19);
        assert_eq!(normalize_key(&f.to_lowercase()).unwrap(), k);
        assert!(normalize_key("0000-0000-0000-0000").is_none());
        assert!(valid_date("2026-12-07"));
        assert!(!valid_date("+026-12-07"));
        assert!(!valid_date(" 026-12-07"));
        assert!(!valid_date("2026-13-07"));
        assert_eq!(clean_version(" 0.0.6 "), "0.0.6");
        assert_eq!(clean_version("1.0<script>"), "");
    }
    #[test]
    fn days() {
        // 2025-12-07 15:42 +08:00
        let ts = 1765093320;
        assert_eq!(fmt_hm(ts, 480), "15:42");
        assert_eq!(fmt_hm(day_start(ts, 480), 480), "00:00");
        assert_eq!(local_minute(ts, 480), 15 * 60 + 42);
        assert_eq!(fmt_date(ts, 480), "2025-12-07");
    }
    #[test]
    fn versions() {
        assert_eq!(version_cmp("0.0.10", "0.0.9"), Ordering::Greater);
        assert_eq!(version_cmp("v0.0.5", "0.0.5"), Ordering::Equal);
    }
}
