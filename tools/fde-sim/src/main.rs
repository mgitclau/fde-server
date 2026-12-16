//! fde-sim: a simulated FDE Recorder client used to test FDE Server.
//!
//! It speaks the device API of docs/API.md §3 over HTTPS and pins the server certificate by the
//! fingerprint carried in the connection code (API.md §2.4), exactly as the real client must.
//!
//! Exit codes: 0 ok, 1 generic failure, 2 bad input, 11 key_bound_elsewhere (409), 12 key_revoked (403),
//! 13 key_not_found (404), 14 unauthorized (401), 15 rate limited (429), 16 company_disabled (403 on enroll),
//! 20 fingerprint mismatch, 21 sha256_mismatch (422 on upload complete).

#![allow(deprecated)] // rustls::crypto::ring::default_provider is fine for a test tool

use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::{DateTime, FixedOffset, SecondsFormat, Utc};
use clap::{ArgAction, Parser, Subcommand};
use data_encoding::BASE32_NOPAD;
use rand::RngCore;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{ring, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme, StreamOwned};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

// ---------------------------------------------------------------------------------------------
// errors / exit codes
// ---------------------------------------------------------------------------------------------

const EXIT_FAIL: i32 = 1;
const EXIT_BAD_INPUT: i32 = 2;
const EXIT_KEY_BOUND: i32 = 11;
const EXIT_KEY_REVOKED: i32 = 12;
const EXIT_KEY_NOT_FOUND: i32 = 13;
const EXIT_UNAUTH: i32 = 14;
const EXIT_RATE: i32 = 15;
const EXIT_COMPANY_DISABLED: i32 = 16;
const EXIT_FP: i32 = 20;
const EXIT_SHA: i32 = 21;

#[derive(Debug)]
struct Fail {
    code: i32,
    msg: String,
    /// stdout already carries the machine readable result; do not print an error object.
    quiet: bool,
}

impl Fail {
    fn new(code: i32, msg: impl Into<String>) -> Fail {
        Fail { code, msg: msg.into(), quiet: false }
    }
    fn quiet(code: i32, msg: impl Into<String>) -> Fail {
        Fail { code, msg: msg.into(), quiet: true }
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        Fail::new(EXIT_FAIL, format!("io error: {e}"))
    }
}
impl From<serde_json::Error> for Fail {
    fn from(e: serde_json::Error) -> Fail {
        Fail::new(EXIT_FAIL, format!("json error: {e}"))
    }
}

type R<T> = Result<T, Fail>;

fn bad<T>(msg: impl Into<String>) -> R<T> {
    Err(Fail::new(EXIT_BAD_INPUT, msg))
}

fn log(msg: impl AsRef<str>) {
    eprintln!("[fde-sim] {}", msg.as_ref());
}

// ---------------------------------------------------------------------------------------------
// fingerprint + connection code
// ---------------------------------------------------------------------------------------------

/// API.md §2.4: base32(RFC 4648, upper case, no padding) of the first 16 bytes of SHA-256(leaf DER).
fn fp_of_der(der: &[u8]) -> String {
    let h = Sha256::digest(der);
    BASE32_NOPAD.encode(&h[..16])
}

fn sha256_hex(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}

fn hex(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

const KEY_ALPHABET: &str = "ABCDEFGHJKMNPQRSTUVWXYZ23456789";

#[derive(Debug, Clone, PartialEq, Eq)]
struct Code {
    host: String,
    port: u16,
    /// as shown, e.g. AQ7M-9K2D-X5FM-7Q2K
    key: String,
    fp: String,
}

fn normalize_key(k: &str) -> String {
    k.chars().filter(|c| *c != '-' && !c.is_whitespace()).collect::<String>().to_uppercase()
}

fn parse_code(code: &str) -> R<Code> {
    let code = code.trim();
    let rest = match code.strip_prefix("fde://") {
        Some(r) => r,
        None => return bad("connection code must start with fde://"),
    };
    let (auth, path) = match rest.split_once('/') {
        Some(x) => x,
        None => return bad("connection code has no path"),
    };
    let (host, port) = match auth.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| Fail::new(EXIT_BAD_INPUT, "bad port in connection code"))?),
        None => (auth.to_string(), 443),
    };
    if host.is_empty() {
        return bad("empty host in connection code");
    }
    let path = match path.strip_prefix("k/") {
        Some(p) => p,
        None => return bad("connection code path must be /k/<KEY>"),
    };
    let (key, query) = match path.split_once('?') {
        Some(x) => x,
        None => return bad("connection code has no ?fp="),
    };
    let norm = normalize_key(key);
    if norm.len() != 16 || !norm.chars().all(|c| KEY_ALPHABET.contains(c)) {
        return bad(format!("key '{key}' is not 16 chars from {KEY_ALPHABET}"));
    }
    let mut fp = None;
    for kv in query.split('&') {
        if let Some(v) = kv.strip_prefix("fp=") {
            fp = Some(v.to_uppercase());
        }
    }
    let fp = match fp {
        Some(f) => f,
        None => return bad("connection code has no fp="),
    };
    if fp.len() != 26 || BASE32_NOPAD.decode(fp.as_bytes()).is_err() {
        return bad(format!("fp '{fp}' is not 26 chars of base32"));
    }
    Ok(Code { host, port, key: key.to_string(), fp })
}

// ---------------------------------------------------------------------------------------------
// TLS: pin the leaf certificate fingerprint
// ---------------------------------------------------------------------------------------------

#[derive(Debug)]
struct PinVerifier {
    fp: String,
    algs: WebPkiSupportedAlgorithms,
    mismatch: Arc<AtomicBool>,
}

impl PinVerifier {
    fn new(fp: &str, mismatch: Arc<AtomicBool>) -> PinVerifier {
        PinVerifier {
            fp: fp.to_uppercase(),
            algs: ring::default_provider().signature_verification_algorithms,
            mismatch,
        }
    }
}

impl ServerCertVerifier for PinVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        let got = fp_of_der(end_entity.as_ref());
        if got == self.fp {
            Ok(ServerCertVerified::assertion())
        } else {
            self.mismatch.store(true, Ordering::SeqCst);
            Err(rustls::Error::General(format!("certificate fingerprint mismatch: expected {} got {}", self.fp, got)))
        }
    }

    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algs)
    }

    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &DigitallySignedStruct) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algs)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algs.supported_schemes()
    }
}

// ---------------------------------------------------------------------------------------------
// minimal HTTP/1.1 client over the pinned TLS connection (one request per connection, so that we can
// cut a request in the middle of its body on purpose)
// ---------------------------------------------------------------------------------------------

struct Resp {
    status: u16,
    body: Vec<u8>,
}

impl Resp {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&self.body).into_owned()))
    }
}

struct Server {
    host: String,
    port: u16,
    fp: String,
}

type Tls = StreamOwned<ClientConnection, TcpStream>;

impl Server {
    fn connect(&self) -> R<Tls> {
        let mismatch = Arc::new(AtomicBool::new(false));
        let cfg = ClientConfig::builder_with_provider(Arc::new(ring::default_provider()))
            .with_protocol_versions(rustls::DEFAULT_VERSIONS)
            .map_err(|e| Fail::new(EXIT_FAIL, format!("tls config: {e}")))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(PinVerifier::new(&self.fp, mismatch.clone())))
            .with_no_client_auth();
        let addr = (self.host.as_str(), self.port)
            .to_socket_addrs()
            .map_err(|e| Fail::new(EXIT_FAIL, format!("cannot resolve {}: {e}", self.host)))?
            .next()
            .ok_or_else(|| Fail::new(EXIT_FAIL, "no address"))?;
        let mut tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(10))
            .map_err(|e| Fail::new(EXIT_FAIL, format!("cannot connect to {}:{}: {e}", self.host, self.port)))?;
        tcp.set_read_timeout(Some(Duration::from_secs(60)))?;
        tcp.set_write_timeout(Some(Duration::from_secs(60)))?;
        let _ = tcp.set_nodelay(true);
        let name = ServerName::try_from(self.host.clone()).map_err(|e| Fail::new(EXIT_BAD_INPUT, format!("bad host: {e}")))?;
        let mut conn = ClientConnection::new(Arc::new(cfg), name).map_err(|e| Fail::new(EXIT_FAIL, format!("tls: {e}")))?;
        // Complete the handshake BEFORE any application byte is written, so a mismatching certificate never
        // sees a request.
        while conn.is_handshaking() {
            if let Err(e) = conn.complete_io(&mut tcp) {
                if mismatch.load(Ordering::SeqCst) {
                    return Err(Fail::new(EXIT_FP, format!("指紋不符：伺服器憑證與連線碼的指紋不一致，已拒絕連線 ({e})")));
                }
                return Err(Fail::new(EXIT_FAIL, format!("tls handshake failed: {e}")));
            }
        }
        if mismatch.load(Ordering::SeqCst) {
            return Err(Fail::new(EXIT_FP, "指紋不符：伺服器憑證與連線碼的指紋不一致，已拒絕連線"));
        }
        Ok(StreamOwned::new(conn, tcp))
    }

    fn head(&self, method: &str, path: &str, token: Option<&str>, ctype: Option<&str>, len: usize) -> String {
        let mut h = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nUser-Agent: fde-sim/0.0.1\r\nAccept: application/json\r\nConnection: close\r\n",
            self.host, self.port
        );
        if let Some(t) = token {
            h.push_str(&format!("Authorization: Bearer {t}\r\n"));
        }
        if let Some(c) = ctype {
            h.push_str(&format!("Content-Type: {c}\r\n"));
        }
        if method != "GET" || len > 0 {
            h.push_str(&format!("Content-Length: {len}\r\n"));
        }
        h.push_str("\r\n");
        h
    }

    fn request(&self, method: &str, path: &str, token: Option<&str>, ctype: Option<&str>, body: &[u8]) -> R<Resp> {
        let mut tls = self.connect()?;
        let head = self.head(method, path, token, ctype, body.len());
        tls.write_all(head.as_bytes())?;
        tls.write_all(body)?;
        tls.flush()?;
        read_response(&mut tls).map_err(|e| Fail::new(EXIT_FAIL, format!("reading response to {method} {path}: {e}")))
    }

    /// JSON request. Retries on 429 (the server rate limits enroll attempts) as long as the wait is sane.
    fn json(&self, method: &str, path: &str, token: Option<&str>, body: Option<&Value>) -> R<(u16, Value)> {
        let bytes = match body {
            Some(b) => serde_json::to_vec(b)?,
            None => Vec::new(),
        };
        let ctype = if body.is_some() { Some("application/json") } else { None };
        let mut tries = 0;
        loop {
            let r = self.request(method, path, token, ctype, &bytes)?;
            let v = r.json();
            if r.status == 429 && tries < 3 {
                let wait = v.get("retry_after_sec").and_then(|x| x.as_u64()).unwrap_or(5);
                if wait > 90 {
                    return Ok((429, v));
                }
                log(format!("429 rate_limited on {method} {path}, sleeping {wait}s"));
                std::thread::sleep(Duration::from_secs(wait + 1));
                tries += 1;
                continue;
            }
            return Ok((r.status, v));
        }
    }

    /// Send the request head with the full Content-Length but only `partial` bytes of the body, then drop the
    /// connection without reading anything: simulates a network cut in the middle of a chunk.
    fn put_and_abort(&self, path: &str, token: &str, full_len: usize, partial: &[u8]) -> R<()> {
        let mut tls = self.connect()?;
        let head = self.head("PUT", path, Some(token), Some("application/octet-stream"), full_len);
        tls.write_all(head.as_bytes())?;
        tls.write_all(partial)?;
        tls.flush()?;
        // Abrupt close: no TLS close_notify, no further bytes.
        let _ = tls.sock.shutdown(std::net::Shutdown::Both);
        Ok(())
    }
}

fn read_response<S: Read>(s: &mut S) -> std::io::Result<Resp> {
    let mut r = BufReader::new(s);
    let mut line = String::new();
    read_line(&mut r, &mut line)?;
    let status: u16 = line
        .split_whitespace()
        .nth(1)
        .and_then(|x| x.parse().ok())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidData, format!("bad status line: {line:?}")))?;
    let mut clen: Option<usize> = None;
    let mut chunked = false;
    loop {
        line.clear();
        read_line(&mut r, &mut line)?;
        let l = line.trim_end();
        if l.is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':') {
            let k = k.trim().to_ascii_lowercase();
            let v = v.trim();
            if k == "content-length" {
                clen = v.parse().ok();
            } else if k == "transfer-encoding" && v.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }
    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            read_line(&mut r, &mut line)?;
            let n = usize::from_str_radix(line.trim().split(';').next().unwrap_or("0"), 16)
                .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "bad chunk size"))?;
            if n == 0 {
                // trailers until blank line
                loop {
                    line.clear();
                    if read_line(&mut r, &mut line).is_err() || line.trim().is_empty() {
                        break;
                    }
                }
                break;
            }
            let mut buf = vec![0u8; n];
            r.read_exact(&mut buf)?;
            body.extend_from_slice(&buf);
            let mut crlf = [0u8; 2];
            r.read_exact(&mut crlf)?;
        }
    } else if let Some(n) = clen {
        body.resize(n, 0);
        r.read_exact(&mut body)?;
    } else if status != 204 && status != 304 {
        match r.read_to_end(&mut body) {
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Resp { status, body })
}

fn read_line<R: BufRead>(r: &mut R, line: &mut String) -> std::io::Result<()> {
    let n = r.read_line(line)?;
    if n == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "connection closed before a full response"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// state file
// ---------------------------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone, Debug, Default)]
struct State {
    host: String,
    port: u16,
    fp: String,
    key: String,
    token: String,
    device_id: i64,
    device_label: String,
    machine: String,
    hostname: String,
    os_family: String,
    app_version: String,
    config_version: i64,
    #[serde(default)]
    utc_offset_min: i32,
    #[serde(default)]
    heartbeat_sec: i64,
    #[serde(default)]
    company_id: i64,
    #[serde(default)]
    key_tail: String,
    #[serde(default)]
    config: Value,
}

impl State {
    fn load(path: &Path) -> R<State> {
        let s = fs::read_to_string(path).map_err(|e| Fail::new(EXIT_BAD_INPUT, format!("cannot read state file {}: {e}", path.display())))?;
        Ok(serde_json::from_str(&s)?)
    }
    fn save(&self, path: &Path) -> R<()> {
        fs::write(path, serde_json::to_string_pretty(self)?)?;
        Ok(())
    }
    fn server(&self) -> Server {
        Server { host: self.host.clone(), port: self.port, fp: self.fp.clone() }
    }
    fn offset(&self) -> FixedOffset {
        let m = if self.utc_offset_min == 0 { 480 } else { self.utc_offset_min };
        FixedOffset::east_opt(m * 60).unwrap_or_else(|| FixedOffset::east_opt(0).unwrap())
    }
}

// ---------------------------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------------------------

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string(v).unwrap());
}

fn result_json(status: u16, body: &Value) -> Value {
    json!({ "status": status, "body": body })
}

fn rfc3339_local(t: DateTime<Utc>, off: FixedOffset) -> String {
    t.with_timezone(&off).to_rfc3339_opts(SecondsFormat::Secs, false)
}

fn err_code(body: &Value) -> String {
    body.get("error").and_then(|e| e.as_str()).unwrap_or("").to_string()
}

/// Maps an unexpected HTTP result to a Fail, printing the result JSON on stdout first.
fn fail_for_status(status: u16, body: &Value, enroll: bool) -> Fail {
    print_json(&result_json(status, body));
    let reason = err_code(body);
    let code = match (status, enroll) {
        (409, true) if reason == "key_bound_elsewhere" => EXIT_KEY_BOUND,
        (403, true) if reason == "company_disabled" => EXIT_COMPANY_DISABLED,
        (403, true) => EXIT_KEY_REVOKED,
        (404, true) => EXIT_KEY_NOT_FOUND,
        (401, _) => EXIT_UNAUTH,
        (429, _) => EXIT_RATE,
        _ => EXIT_FAIL,
    };
    if status == 401 {
        eprintln!("unauthorized: {reason}");
    }
    Fail::quiet(code, format!("HTTP {status} {reason}"))
}

// ---------------------------------------------------------------------------------------------
// enroll
// ---------------------------------------------------------------------------------------------

struct EnrollOpts {
    code: String,
    machine: String,
    hostname: Option<String>,
    os_family: String,
    os: Option<String>,
    app_version: String,
    state: PathBuf,
}

fn do_enroll(o: &EnrollOpts, print: bool) -> R<State> {
    let code = parse_code(&o.code)?;
    let hostname = o.hostname.clone().unwrap_or_else(|| o.machine.to_uppercase());
    let os = o.os.clone().unwrap_or_else(|| if o.os_family == "macos" { "macOS 15.1".into() } else { "Windows 11 Pro 26H2".into() });
    let server = Server { host: code.host.clone(), port: code.port, fp: code.fp.clone() };
    let body = json!({
        "key": code.key,
        "machine_id_hash": sha256_hex(o.machine.as_bytes()),
        "hostname": hostname,
        "os": os,
        "os_family": o.os_family,
        "app_version": o.app_version,
    });
    let (status, resp) = server.json("POST", "/api/v1/enroll", None, Some(&body))?;
    if status != 200 {
        return Err(fail_for_status(status, &resp, true));
    }
    let token = resp.get("device_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if token.is_empty() {
        print_json(&result_json(status, &resp));
        return Err(Fail::quiet(EXIT_FAIL, "enroll response has no device_token"));
    }
    let st = State {
        host: code.host,
        port: code.port,
        fp: code.fp,
        key: code.key,
        token,
        device_id: resp["device"]["id"].as_i64().unwrap_or(0),
        device_label: resp["device"]["label"].as_str().unwrap_or("").to_string(),
        machine: o.machine.clone(),
        hostname,
        os_family: o.os_family.clone(),
        app_version: o.app_version.clone(),
        config_version: resp["config_version"].as_i64().unwrap_or(0),
        utc_offset_min: resp["company"]["utc_offset_min"].as_i64().unwrap_or(480) as i32,
        heartbeat_sec: resp["heartbeat_sec"].as_i64().unwrap_or(60),
        company_id: resp["company"]["id"].as_i64().unwrap_or(0),
        key_tail: resp["key_tail"].as_str().unwrap_or("").to_string(),
        config: resp.get("config").cloned().unwrap_or(Value::Null),
    };
    st.save(&o.state)?;
    if print {
        print_json(&result_json(status, &resp));
    }
    Ok(st)
}

// ---------------------------------------------------------------------------------------------
// heartbeat
// ---------------------------------------------------------------------------------------------

#[derive(Default)]
struct HbOpts {
    kind: String,
    reason: Option<String>,
    profile: String,
    events: Vec<String>,
    detail: Option<String>,
    backlog_mb: Option<f64>,
    app_version: Option<String>,
    /// v0.0.7 file backup: when set, the heartbeat carries file_state, last_ok.file and
    /// count_1h.file_saves / file_versions (an old v0.0.6 client sends none of them)
    file_state: Option<String>,
    file_saves: Option<i64>,
    file_versions: Option<i64>,
    /// `CODE` or `CODE=N` (N defaults to 1), added to errors_1h
    file_errors: Vec<String>,
}

fn build_heartbeat(st: &State, o: &HbOpts) -> Value {
    let off = st.offset();
    let now = Utc::now();
    let t = |secs_ago: i64| rfc3339_local(now - chrono::Duration::seconds(secs_ago), off);
    let macos = st.os_family == "macos";
    let all_perm = json!({ "accessibility": true, "input_monitoring": true, "screen_recording": true });

    let (mut permissions, mut last_ok, mut count, mut errors) = (
        if macos { all_perm.clone() } else { Value::Null },
        json!({ "input": t(5), "screenshot": t(5), "app": t(5), "url": t(5) }),
        json!({ "input": 1284, "screenshot": 96, "app_switch": 31, "url": 58, "browser_min": 22 }),
        json!({}),
    );
    match o.profile.as_str() {
        "normal" => {}
        "no-shots" => {
            last_ok["screenshot"] = json!(t(40 * 60));
            count["screenshot"] = json!(0);
            errors = json!({ "screenshot_capture_failed": 23 });
        }
        "perm-off" => {
            permissions = json!({ "accessibility": true, "input_monitoring": true, "screen_recording": false });
        }
        "idle" => {
            let old = t(20 * 60);
            last_ok = json!({ "input": old, "screenshot": old, "app": old, "url": old });
            count = json!({ "input": 0, "screenshot": 0, "app_switch": 0, "url": 0, "browser_min": 0 });
        }
        _ => {}
    }
    let state = if o.kind.is_empty() {
        if o.profile == "idle" { "idle" } else { "active" }.to_string()
    } else {
        o.kind.clone()
    };
    let mut body = json!({
        "sent_at": t(0),
        "state": state,
        "app_version": o.app_version.clone().unwrap_or_else(|| st.app_version.clone()),
        "os": if macos { "macOS 15.1" } else { "Windows 11 Pro 26H2" },
        "hostname": st.hostname,
        "permissions": permissions,
        "autostart": true,
        "password_set": true,
        "paused": false,
        "last_ok": last_ok,
        "count_1h": count,
        "errors_1h": errors,
        "backlog_mb": o.backlog_mb.unwrap_or(0.0),
        "config_version": st.config_version,
    });
    if let Some(fs) = &o.file_state {
        body["file_state"] = json!(fs);
        body["last_ok"]["file"] = json!(t(60));
        body["count_1h"]["file_saves"] = json!(o.file_saves.unwrap_or(5));
        body["count_1h"]["file_versions"] = json!(o.file_versions.unwrap_or(3));
    }
    for e in &o.file_errors {
        let (code, n) = match e.split_once('=') {
            Some((c, n)) => (c.to_string(), n.trim().parse::<i64>().unwrap_or(1)),
            None => (e.clone(), 1),
        };
        body["errors_1h"][code] = json!(n);
    }
    if state == "shutting_down" {
        body["reason"] = json!(o.reason.clone().unwrap_or_else(|| "user_quit".into()));
    } else if let Some(r) = &o.reason {
        body["reason"] = json!(r);
    }
    if !o.events.is_empty() {
        let evs: Vec<Value> = o
            .events
            .iter()
            .map(|e| json!({ "at": t(1), "type": e, "detail": o.detail.clone().unwrap_or_else(|| format!("fde-sim {e}")) }))
            .collect();
        body["events"] = Value::Array(evs);
    }
    body
}

fn do_heartbeat(st: &mut State, state_path: &Path, o: &HbOpts) -> R<Value> {
    let body = build_heartbeat(st, o);
    let (status, resp) = st.server().json("POST", "/api/v1/heartbeat", Some(&st.token), Some(&body))?;
    if status != 200 {
        return Err(fail_for_status(status, &resp, false));
    }
    if let Some(v) = resp["config_version"].as_i64() {
        st.config_version = v;
    }
    if let Some(c) = resp.get("config") {
        if !c.is_null() {
            st.config = c.clone();
        }
    }
    if let Some(h) = resp["heartbeat_sec"].as_i64() {
        st.heartbeat_sec = h;
    }
    st.save(state_path)?;
    Ok(resp)
}

fn do_command_result(st: &State, id: i64, ok: bool, message: &str) -> R<()> {
    let body = json!({ "ok": ok, "message": message });
    let (status, resp) = st.server().json("POST", &format!("/api/v1/commands/{id}/result"), Some(&st.token), Some(&body))?;
    if status != 200 {
        return Err(fail_for_status(status, &resp, false));
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// upload
// ---------------------------------------------------------------------------------------------

struct UploadOpts {
    size_mb: f64,
    package_id: Option<String>,
    date: Option<String>,
    chunk_mb: f64,
    interrupt_after_mb: Option<f64>,
    corrupt: bool,
    out: Option<PathBuf>,
}

fn mb(x: f64) -> u64 {
    (x * 1048576.0).round() as u64
}

/// Creates a random file; returns (size, sha256 hex).
fn make_random_file(path: &Path, size: u64) -> R<String> {
    let mut f = File::create(path)?;
    let mut h = Sha256::new();
    let mut rng = rand::thread_rng();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = size;
    while left > 0 {
        let n = left.min(buf.len() as u64) as usize;
        rng.fill_bytes(&mut buf[..n]);
        f.write_all(&buf[..n])?;
        h.update(&buf[..n]);
        left -= n as u64;
    }
    f.flush()?;
    Ok(hex(&h.finalize()))
}

struct UploadSession {
    upload_id: String,
    received: u64,
    status: String,
    max_chunk: u64,
}

fn start_upload(st: &State, package_id: &str, date: &str, size: u64, sha: &str) -> R<UploadSession> {
    let body = json!({ "package_id": package_id, "date": date, "size": size, "sha256": sha });
    let (status, resp) = st.server().json("POST", "/api/v1/uploads", Some(&st.token), Some(&body))?;
    if status != 200 {
        return Err(fail_for_status(status, &resp, false));
    }
    let upload_id = resp["upload_id"].as_str().unwrap_or("").to_string();
    if upload_id.is_empty() || !resp["received"].is_u64() {
        print_json(&result_json(status, &resp));
        return Err(Fail::quiet(EXIT_FAIL, "POST /uploads: missing upload_id/received"));
    }
    Ok(UploadSession {
        upload_id,
        received: resp["received"].as_u64().unwrap(),
        status: resp["status"].as_str().unwrap_or("").to_string(),
        max_chunk: resp["max_chunk"].as_u64().unwrap_or(8 * 1048576),
    })
}

/// After a cut connection the server may still be flushing the bytes it already read: poll until `received`
/// stops changing (max ~5 s).
fn settled_session(st: &State, package_id: &str, date: &str, size: u64, sha: &str) -> R<UploadSession> {
    let mut prev = start_upload(st, package_id, date, size, sha)?;
    let t0 = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let cur = start_upload(st, package_id, date, size, sha)?;
        if cur.received == prev.received || t0.elapsed() > Duration::from_secs(5) {
            return Ok(cur);
        }
        prev = cur;
    }
}

fn do_upload(st: &State, o: &UploadOpts) -> R<Value> {
    let size = mb(o.size_mb).max(1);
    let chunk = mb(o.chunk_mb).max(1);
    let _tmp_guard;
    let path = match &o.out {
        Some(p) => p.clone(),
        None => {
            let d = std::env::temp_dir().join(format!("fde-sim-{}", rand::random::<u32>()));
            fs::create_dir_all(&d)?;
            let p = d.join("package.zip");
            _tmp_guard = TmpDir(d);
            p
        }
    };
    log(format!("creating random file {} ({} bytes)", path.display(), size));
    let real_sha = make_random_file(&path, size)?;
    let declared_sha = if o.corrupt {
        let mut c: Vec<char> = real_sha.chars().collect();
        c[0] = if c[0] == '0' { '1' } else { '0' };
        c.into_iter().collect()
    } else {
        real_sha.clone()
    };
    let now = Utc::now().with_timezone(&st.offset());
    let package_id = o.package_id.clone().unwrap_or_else(|| format!("{}-{:04x}", now.format("%Y%m%d-%H%M"), rand::random::<u16>()));
    let date = o.date.clone().unwrap_or_else(|| now.format("%Y-%m-%d").to_string());

    let mut s = start_upload(st, &package_id, &date, size, &declared_sha)?;
    log(format!("upload {} status={} received={} max_chunk={}", s.upload_id, s.status, s.received, s.max_chunk));
    let mut f = File::open(&path)?;
    let interrupt_at = o.interrupt_after_mb.map(mb);
    let mut interrupted = false;
    let mut received_after_interrupt: Option<u64> = None;
    let mut puts = 0u32;
    let mut resyncs = 0u32;
    let mut failures = 0u32;
    let server = st.server();

    while s.received < size && s.status != "complete" {
        let len = chunk.min(s.max_chunk).min(size - s.received);
        let mut buf = vec![0u8; len as usize];
        f.seek(SeekFrom::Start(s.received))?;
        f.read_exact(&mut buf)?;
        let path_q = format!("/api/v1/uploads/{}?offset={}", s.upload_id, s.received);

        if let (Some(at), false) = (interrupt_at, interrupted) {
            if s.received >= at {
                let cut = ((len / 2).max(1)) as usize;
                log(format!("deliberately cutting the connection {cut} bytes into a {len}-byte chunk at offset {}", s.received));
                let before = s.received;
                server.put_and_abort(&path_q, &st.token, buf.len(), &buf[..cut])?;
                interrupted = true;
                let ns = settled_session(st, &package_id, &date, size, &declared_sha)?;
                if ns.received < before || ns.received > before + len {
                    return Err(Fail::new(
                        EXIT_FAIL,
                        format!("after the cut the server reports received={} (expected between {} and {})", ns.received, before, before + len),
                    ));
                }
                log(format!("after the cut the server has received={} (cut at {})", ns.received, before + cut as u64));
                received_after_interrupt = Some(ns.received);
                s = ns;
                continue;
            }
        }

        let r = server.request("PUT", &path_q, Some(&st.token), Some("application/octet-stream"), &buf);
        puts += 1;
        let r = match r {
            Ok(r) => r,
            Err(e) if e.code == EXIT_FP => return Err(e),
            Err(e) => {
                failures += 1;
                if failures > 3 {
                    return Err(e);
                }
                log(format!("PUT failed ({}), asking for received and retrying", e.msg));
                s = start_upload(st, &package_id, &date, size, &declared_sha)?;
                continue;
            }
        };
        let v = r.json();
        match r.status {
            200 => {
                let got = v["received"].as_u64().unwrap_or(u64::MAX);
                if got != s.received + len {
                    print_json(&result_json(r.status, &v));
                    return Err(Fail::quiet(EXIT_FAIL, format!("PUT returned received={got}, expected {}", s.received + len)));
                }
                s.received = got;
            }
            409 if err_code(&v) == "offset_mismatch" => {
                resyncs += 1;
                if resyncs > 5 {
                    print_json(&result_json(r.status, &v));
                    return Err(Fail::quiet(EXIT_FAIL, "too many offset_mismatch"));
                }
                s.received = v["received"].as_u64().unwrap_or(s.received);
            }
            429 => {
                let wait = v["retry_after_sec"].as_u64().unwrap_or(2).min(60);
                std::thread::sleep(Duration::from_secs(wait));
            }
            other => return Err(fail_for_status(other, &v, false)),
        }
    }

    if o.interrupt_after_mb.is_some() && !interrupted {
        log("warning: --interrupt-after-mb was set but the file was too small to interrupt");
    }

    // complete (unless the server says it already has the whole package)
    let mut final_status = s.status.clone();
    if s.status != "complete" {
        let (status, v) = server.json("POST", &format!("/api/v1/uploads/{}/complete", s.upload_id), Some(&st.token), Some(&json!({})))?;
        match status {
            200 if v["ok"] == json!(true) => {}
            422 => {
                let after = start_upload(st, &package_id, &date, size, &declared_sha)?;
                print_json(&json!({
                    "ok": false, "status": 422, "body": v, "error": "sha256_mismatch",
                    "received_after": after.received, "status_after": after.status,
                    "package_id": package_id, "upload_id": s.upload_id,
                }));
                return Err(Fail::quiet(EXIT_SHA, "server answered 422 sha256_mismatch"));
            }
            other => return Err(fail_for_status(other, &v, false)),
        }
        let again = start_upload(st, &package_id, &date, size, &declared_sha)?;
        if again.status != "complete" {
            return Err(Fail::new(EXIT_FAIL, format!("after complete the server says status={:?} received={}", again.status, again.received)));
        }
        final_status = again.status;
    }
    Ok(json!({
        "ok": true,
        "package_id": package_id,
        "upload_id": s.upload_id,
        "date": date,
        "size": size,
        "sha256": real_sha,
        "file": if o.out.is_some() { json!(path.display().to_string()) } else { Value::Null },
        "interrupted": interrupted,
        "received_after_interrupt": received_after_interrupt,
        "puts": puts,
        "offset_resyncs": resyncs,
        "final_status": final_status,
    }))
}

struct TmpDir(PathBuf);
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// ---------------------------------------------------------------------------------------------
// run: the whole flow
// ---------------------------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn do_run(code: &str, machine: &str, state: &Path, os_family: &str, size_mb: f64, chunk_mb: f64, interrupt_mb: Option<f64>, out: Option<PathBuf>, app_version: &str) -> R<Value> {
    log("step 1/6 enroll");
    let mut st = do_enroll(
        &EnrollOpts {
            code: code.to_string(),
            machine: machine.to_string(),
            hostname: None,
            os_family: os_family.to_string(),
            os: None,
            app_version: app_version.to_string(),
            state: state.to_path_buf(),
        },
        false,
    )?;
    // `run` prints exactly one JSON summary line on stdout; progress goes to stderr.
    log("step 2/6 heartbeat");
    let hb = do_heartbeat(&mut st, state, &HbOpts { kind: "active".into(), reason: None, profile: "normal".into(), events: vec!["app_start".into()], detail: None, backlog_mb: Some(0.0), app_version: None, ..Default::default() })?;
    let mut handled = Vec::new();
    log("step 3/6 commands");
    if let Some(cmds) = hb["commands"].as_array() {
        for c in cmds {
            let id = c["id"].as_i64().unwrap_or(0);
            let kind = c["kind"].as_str().unwrap_or("");
            log(format!("command {id} {kind}"));
            do_command_result(&st, id, true, &format!("fde-sim handled {kind}"))?;
            handled.push(json!({ "id": id, "kind": kind }));
        }
    }
    log("step 4/6 upload (with interruption + resume)");
    let up = do_upload(
        &st,
        &UploadOpts { size_mb, package_id: None, date: None, chunk_mb, interrupt_after_mb: interrupt_mb, corrupt: false, out },
    )?;
    log("step 5/6 heartbeat after upload");
    do_heartbeat(&mut st, state, &HbOpts { kind: "active".into(), reason: None, profile: "normal".into(), events: vec![], detail: None, backlog_mb: Some(0.0), app_version: None, ..Default::default() })?;
    log("step 6/6 heartbeat shutting_down");
    do_heartbeat(&mut st, state, &HbOpts { kind: "shutting_down".into(), reason: Some("user_quit".into()), profile: "normal".into(), events: vec![], detail: None, backlog_mb: Some(0.0), app_version: None, ..Default::default() })?;
    Ok(json!({
        "ok": true,
        "state_file": state.display().to_string(),
        "device_id": st.device_id,
        "device_label": st.device_label,
        "company_id": st.company_id,
        "config_version": st.config_version,
        "heartbeat_config": hb.get("config").cloned().unwrap_or(Value::Null),
        "heartbeat_sec": hb["heartbeat_sec"],
        "commands_handled": handled,
        "upload": up,
        "package_id": up["package_id"],
        "date": up["date"],
        "sha256": up["sha256"],
        "size": up["size"],
    }))
}

// ---------------------------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------------------------

#[derive(Parser)]
#[command(name = "fde-sim", version, about = "Simulated FDE Recorder client (certificate fingerprint pinned)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Parse a connection code fde://ip:port/k/KEY?fp=FP
    Parse { code: String },
    /// POST /api/v1/enroll and store the result in --state
    Enroll {
        #[arg(long)]
        code: String,
        #[arg(long)]
        machine: String,
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        hostname: Option<String>,
        #[arg(long, default_value = "windows", value_parser = ["windows", "macos"])]
        os_family: String,
        #[arg(long)]
        os: Option<String>,
        #[arg(long, default_value = "0.0.7")]
        app_version: String,
    },
    /// POST /api/v1/heartbeat
    Heartbeat {
        #[arg(long)]
        state: PathBuf,
        /// active|idle|shutting_down (default: active, or idle for the idle profile)
        #[arg(long, default_value = "", value_parser = ["", "active", "idle", "shutting_down"])]
        kind: String,
        /// system_shutdown|user_quit|password_quit (default user_quit with shutting_down)
        #[arg(long)]
        reason: Option<String>,
        #[arg(long, default_value = "normal", value_parser = ["normal", "no-shots", "perm-off", "idle"])]
        profile: String,
        /// event type to include (repeatable): app_start|password_quit|perm_changed|pause|resume|error|upload_failed
        #[arg(long = "event")]
        events: Vec<String>,
        #[arg(long)]
        detail: Option<String>,
        #[arg(long)]
        backlog_mb: Option<f64>,
        #[arg(long)]
        app_version: Option<String>,
        /// v0.0.7: send file_state (off|waiting_consent|scanning|running|paused|service_stopped|service_missing|
        /// no_permission|disk_full, or anything else to test unknown values) plus last_ok.file and the file counts.
        /// Without it the heartbeat looks like a v0.0.6 client (no file fields).
        #[arg(long)]
        file_state: Option<String>,
        /// count_1h.file_saves (default 5; only with --file-state)
        #[arg(long)]
        file_saves: Option<i64>,
        /// count_1h.file_versions (default 3; only with --file-state)
        #[arg(long)]
        file_versions: Option<i64>,
        /// error code to add to errors_1h, `CODE` or `CODE=N` (repeatable), e.g. file_copy_failed=3
        #[arg(long = "file-error")]
        file_errors: Vec<String>,
    },
    /// POST /api/v1/commands/{id}/result
    CommandResult {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        id: i64,
        #[arg(long, default_value_t = true, action = ArgAction::Set)]
        ok: bool,
        #[arg(long, default_value = "done by fde-sim")]
        message: String,
    },
    /// Chunked upload of a random file, optionally cut in the middle of a chunk and resumed
    Upload {
        #[arg(long)]
        state: PathBuf,
        #[arg(long)]
        size_mb: f64,
        #[arg(long)]
        package_id: Option<String>,
        #[arg(long)]
        date: Option<String>,
        #[arg(long, default_value_t = 1.0)]
        chunk_mb: f64,
        #[arg(long)]
        interrupt_after_mb: Option<f64>,
        /// declare a wrong sha256 so that /complete must answer 422 (exit 21)
        #[arg(long)]
        corrupt: bool,
        /// keep the generated file here (default: temp dir, deleted afterwards)
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Whole flow: enroll, heartbeat, commands, interrupted+resumed upload, complete, shutting_down heartbeat
    Run {
        #[arg(long)]
        code: String,
        #[arg(long)]
        machine: String,
        #[arg(long)]
        state: Option<PathBuf>,
        #[arg(long, default_value = "windows", value_parser = ["windows", "macos"])]
        os_family: String,
        #[arg(long, default_value_t = 3.0)]
        size_mb: f64,
        #[arg(long, default_value_t = 1.0)]
        chunk_mb: f64,
        #[arg(long, default_value_t = 1.0)]
        interrupt_after_mb: f64,
        #[arg(long)]
        out: Option<PathBuf>,
        #[arg(long, default_value = "0.0.7")]
        app_version: String,
    },
}

fn run_cli(cli: Cli) -> R<()> {
    match cli.cmd {
        Cmd::Parse { code } => {
            let c = parse_code(&code)?;
            print_json(&json!({ "host": c.host, "port": c.port, "key": c.key, "key_normalized": normalize_key(&c.key), "fp": c.fp, "server": format!("{}:{}", c.host, c.port) }));
        }
        Cmd::Enroll { code, machine, state, hostname, os_family, os, app_version } => {
            do_enroll(&EnrollOpts { code, machine, hostname, os_family, os, app_version, state }, true)?;
        }
        Cmd::Heartbeat { state, kind, reason, profile, events, detail, backlog_mb, app_version, file_state, file_saves, file_versions, file_errors } => {
            let mut st = State::load(&state)?;
            let resp = do_heartbeat(
                &mut st,
                &state,
                &HbOpts { kind, reason, profile, events, detail, backlog_mb, app_version, file_state, file_saves, file_versions, file_errors },
            )?;
            print_json(&result_json(200, &resp));
        }
        Cmd::CommandResult { state, id, ok, message } => {
            let st = State::load(&state)?;
            do_command_result(&st, id, ok, &message)?;
            print_json(&result_json(200, &json!({})));
        }
        Cmd::Upload { state, size_mb, package_id, date, chunk_mb, interrupt_after_mb, corrupt, out } => {
            let st = State::load(&state)?;
            let v = do_upload(&st, &UploadOpts { size_mb, package_id, date, chunk_mb, interrupt_after_mb, corrupt, out })?;
            print_json(&v);
        }
        Cmd::Run { code, machine, state, os_family, size_mb, chunk_mb, interrupt_after_mb, out, app_version } => {
            let state = state.unwrap_or_else(|| std::env::temp_dir().join(format!("fde-sim-{machine}.json")));
            let v = do_run(&code, &machine, &state, &os_family, size_mb, chunk_mb, Some(interrupt_after_mb), out, &app_version)?;
            print_json(&v);
        }
    }
    Ok(())
}

fn main() {
    let cli = Cli::parse();
    if let Err(e) = run_cli(cli) {
        if !e.quiet {
            print_json(&json!({ "ok": false, "exit": e.code, "message": e.msg }));
        }
        eprintln!("{}", e.msg);
        std::process::exit(e.code);
    }
}

// ---------------------------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn base32_vector() {
        // sha256("abc") = ba7816bf 8f01cfea 414140de 5dae2223 ...; first 16 bytes -> 26 base32 chars
        let h = Sha256::digest(b"abc");
        let fp = BASE32_NOPAD.encode(&h[..16]);
        assert_eq!(fp.len(), 26);
        assert_eq!(fp, fp_of_der(b"abc"));
        assert!(fp.chars().all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c)));
        assert_eq!(&hex(&h[..4]), "ba7816bf");
    }

    #[test]
    fn parse_code_ok() {
        let c = parse_code("fde://203.0.113.10:443/k/AQ7M-9K2D-X5FM-7Q2K?fp=MFRGGZDFMZTWQ2LKNNWG23TPOA").unwrap();
        assert_eq!(c.host, "203.0.113.10");
        assert_eq!(c.port, 443);
        assert_eq!(c.key, "AQ7M-9K2D-X5FM-7Q2K");
        assert_eq!(c.fp, "MFRGGZDFMZTWQ2LKNNWG23TPOA");
        assert_eq!(normalize_key(&c.key), "AQ7M9K2DX5FM7Q2K");
    }

    #[test]
    fn parse_code_bad() {
        assert!(parse_code("http://1.2.3.4/k/AQ7M-9K2D-X5FM-7Q2K?fp=MFRGGZDFMZTWQ2LKNNWG23TPOA").is_err());
        assert!(parse_code("fde://1.2.3.4:443/k/AQ7M-9K2D-X5FM-7Q2K").is_err());
        assert!(parse_code("fde://1.2.3.4:443/k/AQ7M-9K2D-X5FM-7Q2K?fp=SHORT").is_err());
        // 0, O, 1, I, L are not in the alphabet
        assert!(parse_code("fde://1.2.3.4:443/k/AQ7M-9K2D-X5FM-7Q2O?fp=MFRGGZDFMZTWQ2LKNNWG23TPOA").is_err());
        assert!(parse_code("fde://1.2.3.4:99999/k/AQ7M-9K2D-X5FM-7Q2K?fp=MFRGGZDFMZTWQ2LKNNWG23TPOA").is_err());
    }

    fn openssl_cert(dir: &Path, name: &str) -> Option<(Vec<u8>, String)> {
        let key = dir.join(format!("{name}.key"));
        let crt = dir.join(format!("{name}.pem"));
        let st = Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "30", "-subj", "/CN=fde-test", "-addext", "subjectAltName=IP:127.0.0.1", "-keyout"])
            .arg(&key)
            .arg("-out")
            .arg(&crt)
            .output()
            .ok()?;
        if !st.status.success() {
            return None;
        }
        let der = Command::new("openssl").args(["x509", "-outform", "der", "-in"]).arg(&crt).output().ok()?.stdout;
        // reference value computed entirely by openssl: sha256 of the DER, hex
        let mut dg = Command::new("openssl")
            .args(["dgst", "-sha256", "-r"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .ok()?;
        dg.stdin.take().unwrap().write_all(&der).ok()?;
        let out = dg.wait_with_output().ok()?;
        let line = String::from_utf8(out.stdout).ok()?;
        let hexs = line.split_whitespace().next()?.to_string();
        Some((der, hexs))
    }

    #[test]
    fn fingerprint_matches_openssl() {
        let dir = std::env::temp_dir().join(format!("fde-sim-test-{}", rand::random::<u32>()));
        fs::create_dir_all(&dir).unwrap();
        let (der, hexs) = match openssl_cert(&dir, "a") {
            Some(x) => x,
            None => {
                eprintln!("openssl not available, skipping");
                return;
            }
        };
        // truncate to 16 bytes, base32 -- independently of fp_of_der
        let raw: Vec<u8> = (0..32).step_by(2).map(|i| u8::from_str_radix(&hexs[i..i + 2], 16).unwrap()).collect();
        let expected = BASE32_NOPAD.encode(&raw);
        assert_eq!(fp_of_der(&der), expected);
        assert_eq!(expected.len(), 26);

        // verifier: matching fp accepted, others rejected + flagged
        let flag = Arc::new(AtomicBool::new(false));
        let v = PinVerifier::new(&expected.to_lowercase(), flag.clone());
        let name = ServerName::try_from("127.0.0.1").unwrap();
        let cert = CertificateDer::from(der.clone());
        assert!(v.verify_server_cert(&cert, &[], &name, &[], UnixTime::now()).is_ok());
        assert!(!flag.load(Ordering::SeqCst));

        let (der2, _) = openssl_cert(&dir, "b").unwrap();
        let cert2 = CertificateDer::from(der2);
        assert!(v.verify_server_cert(&cert2, &[], &name, &[], UnixTime::now()).is_err());
        assert!(flag.load(Ordering::SeqCst));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn http_response_parsing() {
        let raw = b"HTTP/1.1 409 Conflict\r\ncontent-type: application/json\r\ncontent-length: 40\r\n\r\n{\"error\":\"offset_mismatch\",\"received\":5}";
        let mut c = std::io::Cursor::new(&raw[..]);
        let r = read_response(&mut c).unwrap();
        assert_eq!(r.status, 409);
        assert_eq!(r.json()["received"], 5);
        let raw = b"HTTP/1.1 200 OK\r\ntransfer-encoding: chunked\r\n\r\n5\r\n{\"a\":\r\n2\r\n1}\r\n0\r\n\r\n";
        let mut c = std::io::Cursor::new(&raw[..]);
        let r = read_response(&mut c).unwrap();
        assert_eq!(r.json()["a"], 1);
    }

    #[test]
    fn heartbeat_profiles() {
        let st = State { os_family: "macos".into(), app_version: "0.0.6".into(), hostname: "H".into(), utc_offset_min: 480, ..Default::default() };
        let mk = |profile: &str, kind: &str| HbOpts { kind: kind.into(), profile: profile.into(), ..Default::default() };
        let b = build_heartbeat(&st, &mk("normal", ""));
        assert_eq!(b["state"], "active");
        assert_eq!(b["permissions"]["screen_recording"], true);
        let b = build_heartbeat(&st, &mk("perm-off", ""));
        assert_eq!(b["permissions"]["screen_recording"], false);
        let b = build_heartbeat(&st, &mk("no-shots", ""));
        assert_eq!(b["count_1h"]["screenshot"], 0);
        let b = build_heartbeat(&st, &mk("idle", ""));
        assert_eq!(b["state"], "idle");
        let b = build_heartbeat(&st, &mk("normal", "shutting_down"));
        assert_eq!(b["reason"], "user_quit");
        let win = State { os_family: "windows".into(), ..st };
        assert!(build_heartbeat(&win, &mk("normal", ""))["permissions"].is_null());
        // sent_at is RFC 3339 with the +08:00 offset
        assert!(b["sent_at"].as_str().unwrap().ends_with("+08:00"));
        // v0.0.7 file fields only when asked for
        let plain = build_heartbeat(&win, &mk("normal", ""));
        assert!(plain.get("file_state").is_none() && plain["last_ok"].get("file").is_none() && plain["count_1h"].get("file_versions").is_none());
        let f = HbOpts { profile: "normal".into(), file_state: Some("running".into()), file_versions: Some(7), file_errors: vec!["file_copy_failed=3".into(), "file_locked".into()], ..Default::default() };
        let b = build_heartbeat(&win, &f);
        assert_eq!(b["file_state"], "running");
        assert!(b["last_ok"]["file"].is_string());
        assert_eq!(b["count_1h"]["file_versions"], 7);
        assert_eq!(b["count_1h"]["file_saves"], 5);
        assert_eq!(b["errors_1h"]["file_copy_failed"], 3);
        assert_eq!(b["errors_1h"]["file_locked"], 1);
    }
}
