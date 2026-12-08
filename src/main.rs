//! fde-server: backend for FDE Recorder. See docs/API.md.
mod admin;
mod config;
mod db;
mod device_api;
mod logic;
mod server;
mod settings;
mod storage;
mod tls;
mod util;
mod web;

use clap::{Parser, Subcommand};
use config::Config;
use rusqlite::{params, OptionalExtension};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser)]
#[command(name = "fde-server", version, about = "FDE Recorder 伺服器")]
struct Cli {
    /// Path to config.toml (default /etc/fde-server/config.toml, or env FDE_CONFIG)
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// Run the server (default)
    Serve,
    /// Print version, admin URL and certificate fingerprint
    Info {
        #[arg(long)]
        json: bool,
    },
    /// Manage platform admin accounts
    Admin {
        #[command(subcommand)]
        cmd: AdminCmd,
    },
}

#[derive(Subcommand)]
enum AdminCmd {
    /// Create a platform admin (prints a one-time password unless --password is given)
    Create {
        #[arg(long)]
        username: String,
        #[arg(long)]
        display_name: Option<String>,
        #[arg(long)]
        password: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Give an admin a new one-time password
    ResetPassword {
        #[arg(long)]
        username: String,
        #[arg(long)]
        json: bool,
    },
    /// List admin accounts
    List {
        #[arg(long)]
        json: bool,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_env("FDE_LOG").unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    #[allow(deprecated)]
    let _ = rustls::crypto::ring::default_provider().install_default();
    let cfg = match Config::load(cli.config) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("設定錯誤：{e}");
            return ExitCode::from(2);
        }
    };
    let res = match cli.cmd.unwrap_or(Cmd::Serve) {
        Cmd::Serve => {
            let rt = match tokio::runtime::Runtime::new() {
                Ok(rt) => rt,
                Err(e) => {
                    eprintln!("{e}");
                    return ExitCode::from(1);
                }
            };
            rt.block_on(server::serve(cfg)).map_err(|e| (1u8, e))
        }
        Cmd::Info { json } => info(&cfg, json),
        Cmd::Admin { cmd } => admin_cmd(&cfg, cmd),
    };
    match res {
        Ok(()) => ExitCode::SUCCESS,
        Err((code, msg)) => {
            eprintln!("錯誤：{msg}");
            ExitCode::from(code)
        }
    }
}

type CliResult = Result<(), (u8, String)>;

fn info(cfg: &Config, as_json: bool) -> CliResult {
    let tls = tls::ensure_cert(&cfg.data_dir, cfg.public_ip).map_err(|e| (1, e))?;
    fix_ownership(&cfg.data_dir);
    let v = json!({
        "version": env!("CARGO_PKG_VERSION"),
        "public_ip": cfg.public_ip.map(|i| i.to_string()),
        "port": cfg.port,
        "public_port": cfg.public_port,
        "admin_url": cfg.admin_url(),
        "fingerprint_b32": tls.fp_b32,
        "fingerprint_hex": tls.fp_hex,
        "data_dir": cfg.data_dir.display().to_string(),
        "config_path": cfg.config_path.display().to_string(),
    });
    if as_json {
        println!("{v}");
    } else {
        println!("FDE Server {}", env!("CARGO_PKG_VERSION"));
        println!("後台網址：{}", cfg.admin_url());
        println!("憑證指紋：{}", tls.fp_b32);
        println!("（完整 SHA-256：{}）", tls.fp_hex);
        println!("資料夾：{}", cfg.data_dir.display());
        if cfg.config_path.exists() {
            println!("設定檔：{}", cfg.config_path.display());
        } else {
            println!("設定檔：（沒有，使用環境變數 FDE_*）");
        }
        if cfg.public_ip.is_none() {
            println!("注意：還沒設定 public_ip");
        }
    }
    Ok(())
}

fn admin_cmd(cfg: &Config, cmd: AdminCmd) -> CliResult {
    // make sure the certificate exists too, so `info` right after install shows the same fingerprint
    let _ = tls::ensure_cert(&cfg.data_dir, cfg.public_ip);
    let db = db::Db::open(&cfg.data_dir).map_err(|e| (1, e))?;
    let res = admin_inner(&db, cmd);
    fix_ownership(&cfg.data_dir);
    res
}

fn admin_inner(db: &db::Db, cmd: AdminCmd) -> CliResult {
    let conn = db.lock();
    let e = |x: rusqlite::Error| (1u8, x.to_string());
    match cmd {
        AdminCmd::Create { username, display_name, password, json } => {
            let uname = username.trim().to_lowercase();
            if !admin::valid_username(&uname) {
                return Err((1, "帳號只能用英數字和 . _ -，1–32 個字".into()));
            }
            let exists: Option<i64> = conn.query_row("SELECT id FROM users WHERE username=?1", [&uname], |r| r.get(0)).optional().map_err(e)?;
            if exists.is_some() {
                return Err((3, format!("帳號 {uname} 已經存在")));
            }
            let (pw, generated) = match &password {
                Some(p) if p.chars().count() >= 8 => (p.clone(), false),
                Some(_) => return Err((1, "密碼至少 8 個字元".into())),
                None => (util::random_password(), true),
            };
            let h = admin::hash_password(&pw).map_err(|x| (1, x))?;
            let display = display_name.unwrap_or_else(|| uname.clone());
            conn.execute(
                "INSERT INTO users(username,display_name,role,password_hash,must_change_password,created_at) VALUES(?1,?2,'platform',?3,?4,?5)",
                params![uname, display, h, generated as i64, util::now()],
            )
            .map_err(e)?;
            if json {
                println!("{}", json!({ "username": uname, "password": if generated { Some(pw) } else { None } }));
            } else {
                println!("已建立平台管理員：{uname}");
                if generated {
                    println!("一次性密碼：{pw}");
                    println!("（第一次登入後必須修改密碼）");
                }
            }
            Ok(())
        }
        AdminCmd::ResetPassword { username, json } => {
            let uname = username.trim().to_lowercase();
            let id: Option<i64> = conn.query_row("SELECT id FROM users WHERE username=?1", [&uname], |r| r.get(0)).optional().map_err(e)?;
            let id = id.ok_or_else(|| (3u8, format!("找不到帳號 {uname}")))?;
            let pw = util::random_password();
            let h = admin::hash_password(&pw).map_err(|x| (1, x))?;
            conn.execute(
                "UPDATE users SET password_hash=?1, must_change_password=1, setup_token_hash=NULL, setup_expires=NULL, active=1 WHERE id=?2",
                params![h, id],
            )
            .map_err(e)?;
            conn.execute("DELETE FROM sessions WHERE user_id=?1", [id]).map_err(e)?;
            if json {
                println!("{}", json!({ "username": uname, "password": pw }));
            } else {
                println!("已重設 {uname} 的密碼");
                println!("一次性密碼：{pw}");
                println!("（登入後必須修改密碼）");
            }
            Ok(())
        }
        AdminCmd::List { json } => {
            let mut q = conn
                .prepare("SELECT u.username,u.display_name,u.role,c.name,u.active FROM users u LEFT JOIN companies c ON c.id=u.company_id ORDER BY u.role DESC, u.id")
                .map_err(e)?;
            let rows: Vec<(String, String, String, Option<String>, bool)> = q
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get::<_, i64>(4)? != 0)))
                .map_err(e)?
                .collect::<Result<_, _>>()
                .map_err(e)?;
            if json {
                let v: Vec<_> = rows
                    .iter()
                    .map(|(u, d, r, c, a)| json!({ "username": u, "display_name": d, "role": r, "company": c, "active": a }))
                    .collect();
                println!("{}", serde_json::Value::Array(v));
            } else if rows.is_empty() {
                println!("（還沒有管理員）");
            } else {
                for (u, d, r, c, a) in rows {
                    let role = if r == "platform" { "平台管理員".to_string() } else { format!("公司管理員（{}）", c.unwrap_or_default()) };
                    println!("{u}\t{d}\t{role}{}", if a { "" } else { "\t已停用" });
                }
            }
            Ok(())
        }
    }
}

/// When run as root on a data dir owned by the service user, hand new files back to that user.
fn fix_ownership(data_dir: &Path) {
    use std::os::unix::fs::MetadataExt;
    if unsafe { libc::geteuid() } != 0 {
        return;
    }
    let Ok(meta) = std::fs::metadata(data_dir) else { return };
    let (uid, gid) = (meta.uid(), meta.gid());
    if uid == 0 {
        return;
    }
    let mut changed = false;
    let mut visit = vec![data_dir.to_path_buf()];
    for sub in ["tls", "uploads", "tmp"] {
        visit.push(data_dir.join(sub));
    }
    let mut paths: Vec<PathBuf> = Vec::new();
    for dir in &visit {
        // never follow symlinks (a compromised service user could point tls/ at /etc)
        match std::fs::symlink_metadata(dir) {
            Ok(m) if m.is_dir() => {}
            _ => continue,
        }
        paths.push(dir.clone());
        if let Ok(rd) = std::fs::read_dir(dir) {
            for ent in rd.flatten() {
                let ft = ent.file_type();
                if ft.as_ref().map(|t| t.is_file()).unwrap_or(false) || (ent.path().ends_with(".partial") && ft.map(|t| t.is_dir()).unwrap_or(false)) {
                    paths.push(ent.path());
                }
            }
        }
    }
    for p in paths {
        if let Ok(m) = std::fs::symlink_metadata(&p) {
            if m.uid() != uid {
                use std::os::unix::ffi::OsStrExt;
                if let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) {
                    unsafe {
                        libc::lchown(c.as_ptr(), uid, gid);
                    }
                    changed = true;
                }
            }
        }
    }
    if changed {
        eprintln!("注意：以 root 執行，已把新建立的檔案交還給 {} 的擁有者", data_dir.display());
    }
}
