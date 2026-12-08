//! Configuration: /etc/fde-server/config.toml overridden by FDE_* env vars.
use serde::Deserialize;
use std::net::IpAddr;
use std::path::PathBuf;

pub const DEFAULT_CONFIG: &str = "/etc/fde-server/config.toml";

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    public_ip: Option<String>,
    port: Option<u16>,
    public_port: Option<u16>,
    bind: Option<String>,
    data_dir: Option<PathBuf>,
    display_utc_offset_min: Option<i32>,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub public_ip: Option<IpAddr>,
    pub port: u16,
    pub public_port: u16,
    pub bind: IpAddr,
    pub data_dir: PathBuf,
    pub display_offset_min: i32,
    pub config_path: PathBuf,
    /// Test only (env FDE_TEST_HOOKS=1): enables /api/admin/test/* (run the cleanup now, fake the free disk space).
    pub test_hooks: bool,
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

impl Config {
    pub fn load(path: Option<PathBuf>) -> Result<Config, String> {
        let config_path = path.or_else(|| env("FDE_CONFIG").map(PathBuf::from)).unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG));
        let file: FileConfig = match std::fs::read_to_string(&config_path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("設定檔 {} 格式錯誤：{e}", config_path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => FileConfig::default(),
            Err(e) => return Err(format!("讀不到設定檔 {}：{e}", config_path.display())),
        };
        let parse_u16 = |name: &str, v: Option<u16>| -> Result<Option<u16>, String> {
            match env(name) {
                Some(s) => s.parse().map(Some).map_err(|_| format!("{name} 必須是 1-65535 的數字")),
                None => Ok(v),
            }
        };
        let public_ip = match env("FDE_PUBLIC_IP").or(file.public_ip) {
            Some(s) => Some(s.parse::<IpAddr>().map_err(|_| format!("public_ip「{s}」不是有效的 IP 位址"))?),
            None => None,
        };
        let port = parse_u16("FDE_PORT", file.port)?.unwrap_or(443);
        let public_port = parse_u16("FDE_PUBLIC_PORT", file.public_port)?.unwrap_or(port);
        let bind_s = env("FDE_BIND").or(file.bind).unwrap_or_else(|| "0.0.0.0".into());
        let bind = bind_s.parse::<IpAddr>().map_err(|_| format!("bind「{bind_s}」不是有效的位址"))?;
        let data_dir = env("FDE_DATA_DIR").map(PathBuf::from).or(file.data_dir).unwrap_or_else(|| PathBuf::from("/var/lib/fde-server"));
        let display_offset_min = match env("FDE_DISPLAY_UTC_OFFSET_MIN") {
            Some(s) => s.parse().map_err(|_| "FDE_DISPLAY_UTC_OFFSET_MIN 必須是整數（分鐘）".to_string())?,
            None => file.display_utc_offset_min.unwrap_or(480),
        };
        if !(-720..=840).contains(&display_offset_min) {
            return Err("display_utc_offset_min 超出範圍".into());
        }
        if port == 0 || public_port == 0 {
            return Err("port 不能是 0".into());
        }
        let test_hooks = matches!(env("FDE_TEST_HOOKS").as_deref(), Some("1") | Some("true") | Some("yes"));
        Ok(Config { public_ip, port, public_port, bind, data_dir, display_offset_min, config_path, test_hooks })
    }

    fn host(&self) -> String {
        match self.public_ip {
            Some(IpAddr::V6(v6)) => format!("[{v6}]"),
            Some(ip) => ip.to_string(),
            None => "<public_ip>".into(),
        }
    }

    pub fn admin_url(&self) -> String {
        if self.public_port == 443 {
            format!("https://{}", self.host())
        } else {
            format!("https://{}:{}", self.host(), self.public_port)
        }
    }

    pub fn connection_prefix(&self) -> String {
        format!("fde://{}:{}", self.host(), self.public_port)
    }

    pub fn connection_code(&self, key_formatted: &str, fp: &str) -> String {
        format!("{}/k/{}?fp={}", self.connection_prefix(), key_formatted, fp)
    }

    pub fn setup_link(&self, token: &str) -> String {
        format!("{}/#setup/{}", self.admin_url(), token)
    }
}
