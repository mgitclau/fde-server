//! Self-signed certificate (created once, never rotated automatically) and its fingerprint.
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, SanType};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use sha2::{Digest, Sha256};
use std::io::Write;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct TlsInfo {
    pub cert_path: PathBuf,
    pub key_path: PathBuf,
    pub fp_b32: String,
    pub fp_hex: String,
    pub not_after: Option<i64>,
}

/// Connection-code fingerprint: base32(sha256(der)[..16]), and the full colon-separated hex.
pub fn fingerprint(der: &[u8]) -> (String, String) {
    let d = Sha256::digest(der);
    let b32 = data_encoding::BASE32_NOPAD.encode(&d[..16]);
    let hexs = d.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    (b32, hexs)
}

pub fn ensure_cert(data_dir: &Path, ip: Option<IpAddr>) -> Result<TlsInfo, String> {
    let dir = data_dir.join("tls");
    std::fs::create_dir_all(&dir).map_err(|e| format!("無法建立 {}：{e}", dir.display()))?;
    let cert_path = dir.join("cert.pem");
    let key_path = dir.join("key.pem");
    let info_path = dir.join("info.json");
    if !cert_path.exists() || !key_path.exists() {
        if cert_path.exists() || key_path.exists() {
            return Err(format!("{} 裡只有憑證或金鑰其中一個；請從備份還原，不要刪掉（刪掉會讓所有電腦都要重新連線）", dir.display()));
        }
        let key = KeyPair::generate().map_err(|e| e.to_string())?;
        let mut params = CertificateParams::new(Vec::<String>::new()).map_err(|e| e.to_string())?;
        let mut dn = DistinguishedName::new();
        dn.push(DnType::CommonName, "FDE Server");
        params.distinguished_name = dn;
        if let Some(ip) = ip {
            params.subject_alt_names = vec![SanType::IpAddress(ip)];
        }
        let now = chrono::Utc::now();
        use chrono::Datelike;
        let (y, m, d) = (now.year(), now.month() as u8, now.day() as u8);
        params.not_before = rcgen::date_time_ymd(y - 1, m, d.min(28));
        params.not_after = rcgen::date_time_ymd(y + 20, m, d.min(28));
        let cert = params.self_signed(&key).map_err(|e| e.to_string())?;
        let not_after = chrono::NaiveDate::from_ymd_opt(y + 20, m as u32, d.min(28) as u32)
            .and_then(|d| d.and_hms_opt(0, 0, 0))
            .map(|t| t.and_utc().timestamp());
        write_file(&key_path, key.serialize_pem().as_bytes(), 0o600)?;
        write_file(&cert_path, cert.pem().as_bytes(), 0o644)?;
        let info = serde_json::json!({ "not_after": not_after, "created_at": now.timestamp() });
        write_file(&info_path, info.to_string().as_bytes(), 0o644)?;
        tracing::info!("generated new TLS certificate in {}", dir.display());
    }
    let der = CertificateDer::from_pem_file(&cert_path).map_err(|e| format!("讀不到憑證 {}：{e}", cert_path.display()))?;
    let (fp_b32, fp_hex) = fingerprint(der.as_ref());
    let not_after = std::fs::read_to_string(&info_path)
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| v.get("not_after").and_then(|x| x.as_i64()));
    Ok(TlsInfo { cert_path, key_path, fp_b32, fp_hex, not_after })
}

fn write_file(path: &Path, data: &[u8], mode: u32) -> Result<(), String> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(path)
        .map_err(|e| format!("無法寫入 {}：{e}", path.display()))?;
    f.write_all(data).map_err(|e| e.to_string())?;
    f.sync_all().map_err(|e| e.to_string())
}

pub fn server_config(info: &TlsInfo) -> Result<rustls::ServerConfig, String> {
    let certs = vec![CertificateDer::from_pem_file(&info.cert_path).map_err(|e| e.to_string())?];
    let key = PrivateKeyDer::from_pem_file(&info.key_path).map_err(|e| e.to_string())?;
    #[allow(deprecated)]
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| e.to_string())?;
    cfg.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(cfg)
}

#[cfg(test)]
mod tests {
    #[test]
    fn fp_len() {
        let (b32, hexs) = super::fingerprint(b"hello");
        assert_eq!(b32.len(), 26);
        assert_eq!(hexs.len(), 32 * 3 - 1);
    }
}
