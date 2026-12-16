//! Remote settings (3 layers) and alert rules (2 layers): definitions, defaults, validation.
use serde_json::{json, Map, Value};

pub enum Kind {
    Choice(&'static [(f64, &'static str)]),
    Text(&'static [(&'static str, &'static str)]),
    Range(i64, i64, i64),
    Toggle,
    List,
    /// file extensions (v0.0.7 `fileTypes`): ≤ 100 items, each 1–10 chars [a-z0-9], no duplicates
    ExtList,
}

pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub kind: Kind,
}

pub const FIELDS: &[Field] = &[
    Field { key: "upInterval", label: "多久上傳一次", kind: Kind::Choice(&[(15.0, "每 15 分鐘"), (30.0, "每 30 分鐘"), (60.0, "每 1 小時"), (240.0, "每 4 小時"), (1440.0, "每天一次（18:00）")]) },
    Field { key: "upWindow", label: "只在這些時段上傳", kind: Kind::Text(&[("all", "全天"), ("lunch_night", "午休＋下班後"), ("night", "只在下班後")]) },
    Field { key: "bandwidth", label: "上傳速度上限", kind: Kind::Choice(&[(1.0, "1 Mbps"), (2.0, "2 Mbps"), (5.0, "5 Mbps"), (10.0, "10 Mbps"), (0.0, "不限制")]) },
    Field { key: "keepDays", label: "上傳成功後，本機再保留", kind: Kind::Choice(&[(0.0, "不保留（立即刪除）"), (3.0, "3 天"), (7.0, "7 天"), (14.0, "14 天")]) },
    Field { key: "hb", label: "多久回報一次狀態", kind: Kind::Choice(&[(1.0, "每 1 分鐘"), (2.0, "每 2 分鐘"), (5.0, "每 5 分鐘")]) },
    Field { key: "lostAfter", label: "幾次沒回報算失聯", kind: Kind::Choice(&[(3.0, "連續 3 次"), (5.0, "連續 5 次"), (10.0, "連續 10 次")]) },
    Field { key: "shotGap", label: "兩張截圖最少間隔", kind: Kind::Choice(&[(0.5, "0.5 秒"), (1.0, "1 秒"), (2.0, "2 秒"), (5.0, "5 秒")]) },
    Field { key: "shotWidth", label: "截圖最大寬度", kind: Kind::Choice(&[(1280.0, "1280 px"), (1600.0, "1600 px"), (1920.0, "1920 px"), (2560.0, "2560 px")]) },
    Field { key: "shotQ", label: "截圖畫質", kind: Kind::Range(20, 95, 5) },
    Field { key: "screenshots", label: "截圖", kind: Kind::Toggle },
    Field { key: "clicks", label: "滑鼠點擊", kind: Kind::Toggle },
    Field { key: "element", label: "點到的按鈕、輸入框名稱", kind: Kind::Toggle },
    Field { key: "typed", label: "打字內容", kind: Kind::Toggle },
    Field { key: "shortcuts", label: "快捷鍵", kind: Kind::Toggle },
    Field { key: "appwin", label: "應用程式與視窗切換", kind: Kind::Toggle },
    Field { key: "url", label: "瀏覽器網址", kind: Kind::Toggle },
    Field { key: "wintext", label: "視窗裡的文字", kind: Kind::Toggle },
    Field { key: "clipboard", label: "複製／貼上動作", kind: Kind::Toggle },
    Field { key: "clipContent", label: "複製的文字內容", kind: Kind::Toggle },
    Field { key: "process", label: "各程式的 CPU、記憶體用量", kind: Kind::Toggle },
    Field { key: "excluded", label: "不記錄的應用程式", kind: Kind::List },
    // v0.0.7 file backup
    Field { key: "files", label: "文件備份", kind: Kind::Toggle },
    Field { key: "fileTypes", label: "備份的文件類型", kind: Kind::ExtList },
    Field { key: "fileBigMB", label: "大檔案門檻", kind: Kind::Choice(&[(100.0, "100 MB"), (200.0, "200 MB"), (500.0, "500 MB"), (1000.0, "1000 MB")]) },
    Field { key: "fileBigGap", label: "大檔案最多多久存一個版本", kind: Kind::Choice(&[(10.0, "每 10 分鐘"), (30.0, "每 30 分鐘"), (60.0, "每 1 小時")]) },
];

/// Default `fileTypes`: the Word, Excel and PowerPoint categories of the admin UI.
pub const DEFAULT_FILE_TYPES: &[&str] =
    &["doc", "docx", "docm", "dot", "dotx", "rtf", "odt", "xls", "xlsx", "xlsm", "xlsb", "csv", "ods", "ppt", "pptx", "pptm", "odp"];
pub const FILE_TYPES_MAX: usize = 100;

pub fn defaults() -> Map<String, Value> {
    let v = json!({
        "upInterval": 60, "upWindow": "all", "bandwidth": 5, "keepDays": 3, "hb": 1, "lostAfter": 3,
        "shotGap": 1, "shotWidth": 1600, "shotQ": 60,
        "screenshots": true, "clicks": true, "element": true, "typed": true, "shortcuts": true, "appwin": true,
        "url": true, "wintext": true, "clipboard": true, "clipContent": true, "process": true,
        "excluded": ["1Password", "Bitwarden", "LastPass", "Dashlane", "KeePassXC", "鑰匙圈存取", "認證管理員"],
        "files": false, "fileTypes": DEFAULT_FILE_TYPES, "fileBigMB": 500, "fileBigGap": 30
    });
    v.as_object().cloned().unwrap_or_default()
}

fn field(key: &str) -> Option<&'static Field> {
    FIELDS.iter().find(|f| f.key == key)
}

/// Validate one value; returns the normalized value.
fn check(f: &Field, v: &Value) -> Result<Value, String> {
    let bad = || format!("「{}」的值不正確", f.label);
    match &f.kind {
        Kind::Choice(opts) => {
            let x = v.as_f64().ok_or_else(bad)?;
            if !opts.iter().any(|(o, _)| (o - x).abs() < 1e-9) {
                return Err(bad());
            }
            Ok(if x.fract() == 0.0 { json!(x as i64) } else { json!(x) })
        }
        Kind::Text(opts) => {
            let s = v.as_str().ok_or_else(bad)?;
            if !opts.iter().any(|(o, _)| *o == s) {
                return Err(bad());
            }
            Ok(json!(s))
        }
        Kind::Range(lo, hi, step) => {
            let x = v.as_f64().ok_or_else(bad)?;
            let i = x as i64;
            if x.fract() != 0.0 || i < *lo || i > *hi || (i - lo) % step != 0 {
                return Err(bad());
            }
            Ok(json!(i))
        }
        Kind::Toggle => v.as_bool().map(Value::Bool).ok_or_else(bad),
        Kind::List => {
            let arr = v.as_array().ok_or_else(bad)?;
            if arr.len() > 50 {
                return Err(format!("「{}」最多 50 項", f.label));
            }
            let mut out: Vec<Value> = Vec::new();
            for it in arr {
                let s = it.as_str().ok_or_else(bad)?.trim();
                if s.is_empty() || s.chars().count() > 64 {
                    return Err(format!("「{}」每一項 1–64 個字", f.label));
                }
                if !out.iter().any(|x| x.as_str() == Some(s)) {
                    out.push(json!(s));
                }
            }
            Ok(Value::Array(out))
        }
        Kind::ExtList => {
            let arr = v.as_array().ok_or_else(bad)?;
            if arr.len() > FILE_TYPES_MAX {
                return Err(format!("「{}」最多 {FILE_TYPES_MAX} 種", f.label));
            }
            let mut out: Vec<Value> = Vec::new();
            for it in arr {
                let s = it.as_str().ok_or_else(bad)?;
                if s.is_empty() || s.len() > 10 || !s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
                    let shown: String = s.chars().take(20).collect();
                    return Err(format!("「{}」的副檔名只能是 1–10 個小寫英文字母或數字，不含點：{shown}", f.label));
                }
                if out.iter().any(|x| x.as_str() == Some(s)) {
                    return Err(format!("「{}」有重複的副檔名：{s}", f.label));
                }
                out.push(json!(s));
            }
            Ok(Value::Array(out))
        }
    }
}

/// Validate a (partial) layer. Unknown keys are rejected.
pub fn validate_layer(layer: &Value) -> Result<Map<String, Value>, String> {
    let obj = layer.as_object().ok_or("設定必須是物件")?;
    let mut out = Map::new();
    for (k, v) in obj {
        let f = field(k).ok_or_else(|| format!("不認得的設定項目：{k}"))?;
        out.insert(k.clone(), check(f, v)?);
    }
    Ok(out)
}

pub fn same(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 1e-9,
        _ => a == b,
    }
}

/// Drop keys whose value equals the parent's effective value.
pub fn strip_equal(layer: &mut Map<String, Value>, parent: &Map<String, Value>) {
    layer.retain(|k, v| parent.get(k).map(|p| !same(p, v)).unwrap_or(true));
}

pub fn merged(base: &Map<String, Value>, over: Option<&Map<String, Value>>) -> Map<String, Value> {
    let mut out = base.clone();
    if let Some(o) = over {
        for (k, v) in o {
            out.insert(k.clone(), v.clone());
        }
    }
    out
}

pub fn value_text(key: &str, v: Option<&Value>) -> String {
    let Some(v) = v else { return "恢復繼承".into() };
    let Some(f) = field(key) else { return v.to_string() };
    match &f.kind {
        Kind::Choice(opts) => {
            let x = v.as_f64().unwrap_or(f64::NAN);
            opts.iter().find(|(o, _)| (o - x).abs() < 1e-9).map(|(_, l)| l.to_string()).unwrap_or_else(|| v.to_string())
        }
        Kind::Text(opts) => {
            let s = v.as_str().unwrap_or("");
            opts.iter().find(|(o, _)| *o == s).map(|(_, l)| l.to_string()).unwrap_or_else(|| s.to_string())
        }
        Kind::Range(..) => v.to_string(),
        Kind::Toggle => if v.as_bool() == Some(true) { "開啟".into() } else { "關閉".into() },
        Kind::List => v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join("、")).unwrap_or_default(),
        Kind::ExtList => {
            let a: Vec<&str> = v.as_array().map(|a| a.iter().filter_map(|x| x.as_str()).collect()).unwrap_or_default();
            match a.len() {
                0 => "（沒有勾選任何類型）".into(),
                1..=12 => a.join(" "),
                n => format!("{} …共 {n} 種", a[..12].join(" ")),
            }
        }
    }
}

/// Human readable diff between two versions of one layer, e.g. "複製的文字內容 → 關閉".
pub fn diff_text(old: &Map<String, Value>, new: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    for f in FIELDS {
        let (a, b) = (old.get(f.key), new.get(f.key));
        let changed = match (a, b) {
            (Some(x), Some(y)) => !same(x, y),
            (None, None) => false,
            _ => true,
        };
        if changed {
            out.push(format!("{} → {}", f.label, value_text(f.key, b)));
        }
    }
    out
}

pub fn get_i64(m: &Map<String, Value>, k: &str, dflt: i64) -> i64 {
    m.get(k).and_then(|v| v.as_f64()).map(|x| x as i64).unwrap_or(dflt)
}

pub fn get_bool(m: &Map<String, Value>, k: &str) -> bool {
    m.get(k).and_then(|v| v.as_bool()).unwrap_or(true)
}

/// Upload window ranges in local minutes.
pub fn window_ranges(win: &str) -> &'static [(i64, i64)] {
    match win {
        "lunch_night" => &[(0, 480), (720, 780), (1080, 1440)],
        "night" => &[(0, 480), (1080, 1440)],
        _ => &[(0, 1440)],
    }
}

/// Upload ticks (local minutes of day).
pub fn upload_ticks(s: &Map<String, Value>) -> Vec<i64> {
    let interval = get_i64(s, "upInterval", 60).max(1);
    let r = window_ranges(s.get("upWindow").and_then(|v| v.as_str()).unwrap_or("all"));
    let in_w = |m: i64| r.iter().any(|(a, b)| m >= *a && m < *b);
    if interval == 1440 {
        return vec![if in_w(1080) { 1080 } else { r[0].0 }];
    }
    (0..1440).step_by(interval as usize).filter(|m| in_w(*m)).collect()
}

// ---------------------------------------------------------------- alert rules

pub struct RuleDef {
    pub key: &'static str,
    pub label: &'static str,
    pub severity: &'static str,
    pub options: Option<&'static [i64]>,
    pub unit: Option<&'static str>,
    pub default_on: bool,
    pub default_threshold: Option<i64>,
    pub note: Option<&'static str>,
}

pub const RULES: &[RuleDef] = &[
    RuleDef { key: "lost", label: "失聯（沒心跳，也沒說要關機）超過", severity: "crit", options: Some(&[15, 30, 60, 120]), unit: Some("min"), default_on: true, default_threshold: Some(30), note: None },
    RuleDef { key: "perm", label: "權限被關閉", severity: "crit", options: None, unit: None, default_on: true, default_threshold: None, note: Some("立即") },
    RuleDef { key: "silent", label: "有人在用電腦，某一項卻沒記到（紅）或明顯偏少（黃），持續超過", severity: "crit", options: Some(&[5, 15, 30]), unit: Some("min"), default_on: true, default_threshold: Some(15), note: None },
    RuleDef { key: "backlog", label: "待上傳積壓超過", severity: "warn", options: Some(&[200, 500, 1000]), unit: Some("MB"), default_on: true, default_threshold: Some(500), note: None },
    RuleDef { key: "quit", label: "有人用密碼退出軟體", severity: "warn", options: None, unit: None, default_on: true, default_threshold: None, note: Some("立即") },
    RuleDef { key: "version", label: "版本落後最新版", severity: "warn", options: None, unit: None, default_on: true, default_threshold: None, note: Some("開機時") },
    RuleDef { key: "noboot", label: "上班日整天沒開機", severity: "warn", options: None, unit: None, default_on: false, default_threshold: None, note: Some("每天 18:00") },
];

#[derive(Clone, Copy, Debug)]
pub struct Rule {
    pub on: bool,
    pub threshold: Option<i64>,
}

pub fn rule_defaults() -> Map<String, Value> {
    let mut m = Map::new();
    for r in RULES {
        m.insert(r.key.into(), json!({ "on": r.default_on, "threshold": r.default_threshold }));
    }
    m
}

/// Validate a rules update `{key: {on, threshold}}`.
pub fn validate_rules(v: &Value) -> Result<Map<String, Value>, String> {
    let obj = v.as_object().ok_or("規則格式不正確")?;
    let mut out = Map::new();
    for (k, val) in obj {
        let def = RULES.iter().find(|r| r.key == k).ok_or_else(|| format!("不認得的規則：{k}"))?;
        let on = val.get("on").and_then(|x| x.as_bool()).ok_or_else(|| format!("規則 {k} 缺少 on"))?;
        let threshold = match (def.options, val.get("threshold")) {
            (Some(opts), Some(t)) if !t.is_null() => {
                let t = t.as_i64().ok_or_else(|| format!("規則 {k} 的門檻不正確"))?;
                if !opts.contains(&t) {
                    return Err(format!("規則 {k} 的門檻不正確"));
                }
                Some(t)
            }
            (Some(_), _) => def.default_threshold,
            (None, _) => None,
        };
        out.insert(k.clone(), json!({ "on": on, "threshold": threshold }));
    }
    Ok(out)
}

pub fn rule_of(m: &Map<String, Value>, key: &str) -> Rule {
    let def = RULES.iter().find(|r| r.key == key);
    let v = m.get(key);
    Rule {
        on: v.and_then(|x| x.get("on")).and_then(|x| x.as_bool()).unwrap_or(def.map(|d| d.default_on).unwrap_or(false)),
        threshold: v
            .and_then(|x| x.get("threshold"))
            .and_then(|x| x.as_i64())
            .or(def.and_then(|d| d.default_threshold)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validate() {
        assert!(validate_layer(&json!({"upInterval": 30})).is_ok());
        assert!(validate_layer(&json!({"upInterval": 31})).is_err());
        assert!(validate_layer(&json!({"nope": 1})).is_err());
        assert!(validate_layer(&json!({"shotQ": 65})).is_ok());
        assert!(validate_layer(&json!({"shotQ": 66})).is_err());
        assert!(validate_layer(&json!({"shotGap": 0.5})).is_ok());
        let d = defaults();
        assert!(validate_layer(&Value::Object(d.clone())).is_ok());
        assert_eq!(d.len(), FIELDS.len());
    }
    #[test]
    fn file_backup_keys() {
        let d = defaults();
        assert_eq!(d["files"], json!(false));
        assert_eq!(d["fileBigMB"], json!(500));
        assert_eq!(d["fileBigGap"], json!(30));
        assert_eq!(d["fileTypes"].as_array().unwrap().len(), 17);
        assert_eq!(d["fileTypes"][0], json!("doc"));
        assert_eq!(d["fileTypes"][16], json!("odp"));
        // valid
        for ok in [
            json!({"files": true}),
            json!({"files": false}),
            json!({"fileTypes": []}),
            json!({"fileTypes": ["psd", "psb", "3dm", "jtd", "abcdefghij"]}),
            json!({"fileBigMB": 100}),
            json!({"fileBigMB": 1000}),
            json!({"fileBigMB": 200.0}),
            json!({"fileBigGap": 10}),
            json!({"fileBigGap": 60}),
        ] {
            assert!(validate_layer(&ok).is_ok(), "{ok}");
        }
        let hundred: Vec<String> = (0..100).map(|i| format!("x{i}")).collect();
        assert!(validate_layer(&json!({ "fileTypes": hundred })).is_ok());
        let too_many: Vec<String> = (0..101).map(|i| format!("x{i}")).collect();
        assert!(validate_layer(&json!({ "fileTypes": too_many })).is_err());
        // invalid
        for bad in [
            json!({"files": "yes"}),
            json!({"files": 1}),
            json!({"files": null}),
            json!({"fileTypes": "docx"}),
            json!({"fileTypes": ["DOCX"]}),
            json!({"fileTypes": [".docx"]}),
            json!({"fileTypes": [" docx"]}),
            json!({"fileTypes": [""]}),
            json!({"fileTypes": ["abcdefghijk"]}),
            json!({"fileTypes": ["檔案"]}),
            json!({"fileTypes": ["tar.gz"]}),
            json!({"fileTypes": [1]}),
            json!({"fileTypes": ["docx", "docx"]}),
            json!({"fileBigMB": 300}),
            json!({"fileBigMB": "500"}),
            json!({"fileBigMB": 0}),
            json!({"fileBigGap": 15}),
            json!({"fileBigGap": 0}),
            json!({"fileBigGap": 30.5}),
            json!({"fileTypez": []}),
        ] {
            assert!(validate_layer(&bad).is_err(), "{bad}");
        }
        // a stored v0.0.6 `all` layer (no file keys) still yields the defaults
        let old_all = json!({"keepDays": 7}).as_object().cloned().unwrap();
        let m = merged(&defaults(), Some(&old_all));
        assert_eq!(m["keepDays"], json!(7));
        assert_eq!(m["files"], json!(false));
        assert_eq!(m["fileTypes"], d["fileTypes"]);
        // layering: a child equal to the parent is stripped, a different value is kept
        let mut child = validate_layer(&json!({"files": false, "fileBigMB": 1000, "fileTypes": DEFAULT_FILE_TYPES})).unwrap();
        strip_equal(&mut child, &m);
        assert_eq!(child.len(), 1);
        assert_eq!(child["fileBigMB"], json!(1000));
        // readable diff
        let diff = diff_text(&Map::new(), &validate_layer(&json!({"files": true, "fileBigGap": 10, "fileTypes": ["psd", "psb"]})).unwrap());
        assert!(diff.contains(&"文件備份 → 開啟".to_string()), "{diff:?}");
        assert!(diff.contains(&"備份的文件類型 → psd psb".to_string()), "{diff:?}");
        assert!(diff.contains(&"大檔案最多多久存一個版本 → 每 10 分鐘".to_string()), "{diff:?}");
        assert_eq!(value_text("fileTypes", Some(&d["fileTypes"])), "doc docx docm dot dotx rtf odt xls xlsx xlsm xlsb csv …共 17 種");
        assert_eq!(value_text("fileTypes", Some(&json!([]))), "（沒有勾選任何類型）");
    }
    #[test]
    fn ticks() {
        let mut s = defaults();
        assert_eq!(upload_ticks(&s).len(), 24);
        s.insert("upWindow".into(), json!("lunch_night"));
        assert_eq!(upload_ticks(&s), vec![0, 60, 120, 180, 240, 300, 360, 420, 720, 1080, 1140, 1200, 1260, 1320, 1380]);
        s.insert("upInterval".into(), json!(1440));
        assert_eq!(upload_ticks(&s), vec![1080]);
    }
}
