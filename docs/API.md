# FDE Server — Interface Contract (v0.0.7)

This file is the single source of truth shared by the server core, the admin web UI,
the deployment scripts, the simulated client and the real client (FDE Recorder v0.0.7).
If something here is ambiguous, ask; don't guess differently in two places.

Version history: v0.0.1 first release. **v0.0.6** (server and client share version numbers from now on; the server
skipped 0.0.2–0.0.5): the device API (§3) is unchanged. New: upload retention (§4.7), the server disk alert (§4.8),
`410 expired` for days past retention (§5.2), server alerts in §5.3, the retention setting (§5.8) and test hooks (§5.10).
**v0.0.7** (file backup): four new remote settings keys `files`, `fileTypes`, `fileBigMB`, `fileBigGap` (§4.5); new optional
heartbeat fields `file_state`, `last_ok.file`, `count_1h.file_saves` / `file_versions` and `file_*` error codes (§3.2); a sixth
light `file` (§4.3, §5.2); packages may contain file versions (§3.4, informative — the server does not read packages).
Everything is backward compatible: v0.0.6 clients keep working unchanged (they ignore the new config keys, and the `file`
light only asks for an update when a company turns file backup on).

- One binary `fde-server` (Rust, axum + tokio, SQLite via rusqlite, rustls, rcgen, argon2).
- The admin web UI is static files in `web/`, embedded into the binary (rust-embed) and served at `/`.
- All UI text is **Traditional Chinese (Taiwan)**.
- HTTPS only, self-signed certificate; clients pin the certificate fingerprint.

---------------------------------------------------------------------------------------------------

## 1. Repository layout

```
Cargo.toml            server crate (package `fde-server`); `tools/` is excluded from the workspace
src/                  server Rust code                                   (owner: core)
web/                  admin UI: index.html, app.js, style.css, … (no build step, no CDN) (owner: UI)
docs/API.md           this file
install.sh            method A installer (repo root, fetched from raw.githubusercontent) (owner: deploy)
docker-compose.yml    method B                                                         (owner: deploy)
Dockerfile            image for ghcr.io/mgitclau/fde-server                            (owner: deploy)
deploy/fde-server.service   systemd unit for methods A and C                           (owner: deploy)
.github/workflows/    CI: build + release on tag v*                                    (owner: deploy)
README.md             Traditional Chinese, three install methods                       (owner: deploy)
tools/fde-sim/        simulated client, standalone crate with its own [workspace]      (owner: tests)
tests/                end-to-end test scripts                                          (owner: tests)
```

## 2. Configuration, files, CLI

### 2.1 Config file — `/etc/fde-server/config.toml` (default path; override with `--config PATH` or env `FDE_CONFIG`)
```toml
public_ip   = "203.0.113.10"   # required: the IP clients connect to (goes into connection codes)
port        = 443              # listen port (default 443)
public_port = 443              # optional, port written into connection codes (default = port)
bind        = "0.0.0.0"        # optional, listen address (default 0.0.0.0)
data_dir    = "/var/lib/fde-server"   # default
display_utc_offset_min = 480   # optional, time zone used by the admin UI for "today" & display (default 480 = Taipei)
```
Every key can be overridden by env: `FDE_PUBLIC_IP`, `FDE_PORT`, `FDE_PUBLIC_PORT`, `FDE_BIND`,
`FDE_DATA_DIR`, `FDE_DISPLAY_UTC_OFFSET_MIN`. Env wins over the file. A missing config file is fine
if the env provides `public_ip` (this is how Docker runs). `serve` refuses to start without `public_ip`.

Test only: env `FDE_TEST_HOOKS=1` enables `/api/admin/test/*` (§5.10) so the end-to-end test can run the daily
cleanup at once and fake the free disk space. Never set it on a real server (it is off unless the env says `1`).
The upload retention setting (§4.7) is NOT in the config file; it is stored in the database and changed in the admin UI.

### 2.2 Data directory (`data_dir`)
```
fde.db                SQLite (WAL)
tls/cert.pem          self-signed cert (ECDSA P-256, SAN = public_ip, valid 20 years)
tls/key.pem           private key (mode 0600)
uploads/<company_id>/<device_id>/<YYYY-MM-DD>/<package_id>.zip   completed packages
uploads/.partial/<upload_id>.part                                in-progress uploads
tmp/                  temporary files (day bundles for download)
```
The cert is created once (first `serve`/`info`/`admin` run) and **never regenerated automatically**
(clients pin it). Changing `public_ip` does not require a new cert.

### 2.3 CLI
```
fde-server [serve] [--config PATH]           run the server (default subcommand)
fde-server info [--json] [--config PATH]     print version, admin URL, fingerprint (creates cert if missing)
fde-server admin create --username U [--display-name N] [--password P] [--json]
                                             create a PLATFORM admin. If --password is omitted a random
                                             one-time password is generated and printed; the user must
                                             change it at first login. Fails (exit 3) if U exists.
fde-server admin reset-password --username U [--json]   new one-time password (must change at login)
fde-server admin list [--json]               list admin accounts
fde-server --version                          prints "fde-server 0.0.7"
```
`info --json` → `{"version","public_ip","port","public_port","admin_url","fingerprint_b32","fingerprint_hex","data_dir","config_path"}`
`admin create --json` / `reset-password --json` → `{"username","password"}` (`password` null if given on the command line)
`admin list --json` → `[{"username","display_name","role","company","active"}]`

These subcommands open the same SQLite file as the running service (WAL makes this safe). They must be run
as the user that owns `data_dir` (`sudo -u fde-server fde-server admin create …`). When run as root on a
data_dir owned by someone else, the binary prints a warning and fixes ownership of files it created.

Exit codes: 0 ok, 1 generic error, 2 bad config, 3 already exists / not found.

### 2.4 Connection code & fingerprint
```
fde://<public_ip>:<public_port>/k/<KEY>?fp=<FP>
fde://203.0.113.10:443/k/AQ7M-9K2D-X5FM-7Q2K?fp=MFRGGZDFMZTWQ2LKNNWG23TPOA
```
- KEY: 16 chars from `ABCDEFGHJKMNPQRSTUVWXYZ23456789` (31 symbols, no 0/O/1/I/L), shown as 4 groups of 4.
  Server normalizes (uppercase, strip `-` and spaces) and stores only `sha256(normalized)`; it keeps the last
  4 chars ("tail") for display (`fde_••••7Q2K`).
- FP: `base32(RFC 4648, uppercase, no padding)` of the **first 16 bytes of SHA-256 over the leaf certificate DER**
  → 26 characters. Client must compute the same from the presented cert and refuse on mismatch
  (hostname verification is not used; the IP is not a DNS name).
- The admin UI also shows `fingerprint_hex` (full SHA-256, colon-separated) in "伺服器資訊".

---------------------------------------------------------------------------------------------------

## 3. Device API (used by FDE Recorder) — `https://<ip>:<port>/api/v1/…`

- JSON bodies, UTF-8. Max JSON body 256 KB.
- Times sent by the device are RFC 3339 **with offset** (device local time), e.g. `2026-12-07T15:41:48+08:00`.
  Times sent by the server in this API are RFC 3339 UTC (`…Z`).
- Errors: HTTP status + `{"error":"<code>","message":"<繁中說明>"}`.
- Authenticated endpoints use `Authorization: Bearer <device_token>`. Invalid token → **401** with `error` one of:
  - `key_revoked` (key 停用), `unbound` (key 已解綁這台), `company_disabled` (公司帳號停用), `invalid_token`.
  The client shows 「金鑰已停用」/「已解綁」/「公司帳號已停用」 and stops heartbeats/uploads (it may retry enroll only
  after the user enters a new code).
- Rate limit → **429** `{"error":"rate_limited","retry_after_sec":N}`.

### 3.1 `POST /api/v1/enroll`
Request:
```json
{ "key": "AQ7M-9K2D-X5FM-7Q2K",
  "machine_id_hash": "hex sha256 of the OS machine id (64 hex chars)",
  "hostname": "ACC-PC01", "os": "Windows 11 Pro 26H2", "os_family": "windows|macos",
  "app_version": "0.0.7" }
```
Rules:
- key not found → 404 `key_not_found`; key revoked → 403 `key_revoked`; company disabled → 403 `company_disabled`.
- key unused → create device, bind key, issue token → 200.
- key bound to a device with the **same** `machine_id_hash` → re-enroll: rotate token (old one stops working), 200.
- key bound to a device with a **different** `machine_id_hash` → 409 `key_bound_elsewhere`.
- Rate limit: per source IP max 10 enroll attempts / minute and 30 failed attempts / hour.

Response 200:
```json
{ "device_token": "fdt_<43 chars base64url>",
  "device": { "id": 7, "label": "TW-01" },
  "company": { "id": 1, "name": "A 公司", "utc_offset_min": 480 },
  "user": { "name": "陳怡君", "dept": "會計" },
  "key_tail": "7Q2K",
  "config_version": 12,
  "config": { …effective settings, §5… },
  "heartbeat_sec": 60,
  "server_time": "2026-12-07T07:41:48Z" }
```
`device.label` = company prefix + `-` + 2-digit running number per company (`TW-01`, `JP-03`), assigned at first bind.
A device is a (key, machine) binding: after 解綁 and enrolling the same key on another machine you get a NEW device
(new id and label); the old device row is kept for history (status `detached`).

### 3.2 `POST /api/v1/heartbeat`  (Bearer token)
Request (all fields except `state` optional; send what you have):
```json
{ "sent_at": "2026-12-07T15:41:48+08:00",
  "state": "active|idle|shutting_down",
  "reason": "system_shutdown|user_quit|password_quit",      // only with shutting_down
  "app_version": "0.0.7", "os": "Windows 11 Pro 26H2", "hostname": "ACC-PC01",
  "permissions": { "accessibility": true, "input_monitoring": true, "screen_recording": false },  // macOS; omit/null on Windows
  "autostart": true, "password_set": true, "paused": false,
  "last_ok":  { "input": "<rfc3339|null>", "screenshot": "…", "app": "…", "url": "…", "file": "…" },
  "count_1h": { "input": 1284, "screenshot": 96, "app_switch": 31, "url": 58, "browser_min": 22, "file_saves": 12, "file_versions": 7 },
  "errors_1h": { "screenshot_capture_failed": 23, "file_locked": 2 },
  "file_state": "off|waiting_consent|scanning|running|paused|service_stopped|service_missing|no_permission|disk_full",   // v0.0.7
  "backlog_mb": 42.5,
  "config_version": 12,
  "events": [ { "at": "…", "type": "app_start|password_quit|perm_changed|pause|resume|error|upload_failed", "detail": "text" } ] }
```
Semantics for the client:
- `state`: `active` = keyboard/mouse activity within the last heartbeat interval; `idle` = running but no activity;
  `shutting_down` = sent once right before quitting / OS shutdown (with `reason`).
- `last_ok.X` = last time capture X **succeeded**. `app` should be refreshed whenever reading the focused app/window
  succeeds (also without a switch); `url` whenever reading a browser URL succeeds.
- `count_1h.X` = successes in the last 60 minutes. `browser_min` = minutes in the last hour a browser was focused.
- `errors_1h`: counts per error code in the last hour; prefixes map to items: `input_*`, `screenshot_*`, `app_*`, `url_*`,
  `file_*` (v0.0.7, e.g. `file_copy_failed`, `file_locked`).
- `events`: things that happened since the previous heartbeat (server de-duplicates by `(type, at)`).
- v0.0.7 file backup (all optional; a client without file backup omits them, and the server treats "no `file_state`" as
  an old client):
  - `file_state` (string): `off` = file backup is off on this computer; `waiting_consent` = turned on, waiting for the
    employee to accept the updated notice; `scanning` = first inventory of existing files; `running` = backing up;
    `paused` = recording is paused, so file backup is too; `service_stopped` = the Windows file backup service is installed
    but not running; `service_missing` = the service is not installed; `no_permission` = macOS Full Disk Access is
    missing; `disk_full` = the local space limit for file versions is reached, only save events are recorded.
    Send the state the computer is really in (also `off` while the remote setting is on but not applied yet).
    Any other string is accepted and shown as an unknown state (yellow light); a non-string → 400 like other bad fields.
  - `last_ok.file` = last time a file version was stored successfully.
  - `count_1h.file_saves` = save events recorded in the last 60 minutes (valid, doubtful and download events together);
    `count_1h.file_versions` = file versions (contents) stored in the last 60 minutes.
- The server keeps the whole body as received (`last_heartbeat_raw`, §5.2) and computes the lights from it; unknown fields
  and unknown keys inside `last_ok` / `count_1h` / `errors_1h` are kept and ignored.

Response 200:
```json
{ "server_time": "…Z",
  "config_version": 13,
  "config": { … },                 // present only when the device's config_version differs
  "commands": [ { "id": 5, "kind": "upload_now|recheck|pause|resume", "created_at": "…Z" } ],
  "heartbeat_sec": 60 }
```
`commands` contains every command for this device that has no result yet and is < 24 h old; the client must
de-duplicate by `id` and report each with §3.3. `heartbeat_sec` = effective `hb` × 60.

### 3.3 `POST /api/v1/commands/{id}/result`  (Bearer)
`{ "ok": true, "message": "已上傳 3 包，共 42 MB" }` → 200 `{}`. Command of another device → 404.

### 3.4 Uploads (Bearer)
A package is one zip file produced by the client. `package_id` is client-chosen, `[A-Za-z0-9_-]{1,64}`, unique per device.

`POST /api/v1/uploads`
```json
{ "package_id": "20261207-1500-a1b2", "date": "2026-12-07", "size": 44040192, "sha256": "<64 hex>" }
```
→ 200 `{ "upload_id": "<32 hex>", "received": 0, "status": "partial|complete", "max_chunk": 8388608 }`
- Same `package_id` already known with same size+sha256 → returns the existing upload (resume point in `received`;
  `status:"complete"` means the client may delete its local copy).
- Same `package_id` with different size/sha → 409 `package_conflict`.
- `size` > 4 GiB → 413 `too_large`. Not enough disk (free < size + every unfinished upload's remaining bytes + 1 GiB)
  → 507 `insufficient_storage` (unchanged in v0.0.6: the client keeps the package queued, its backlog grows, and it
  retries later).
- `date` is the package's record date (client local). Any valid date is accepted, also one already past the server's
  retention (§4.7); such a package is stored and then deleted at the next daily cleanup.

`PUT /api/v1/uploads/{upload_id}?offset=N`  body = raw bytes (`application/octet-stream`), ≤ `max_chunk` (8 MiB)
- `N` must equal the current `received`, else 409 `{"error":"offset_mismatch","received":R}`.
- Writing past `size` → 400 `too_much_data`.
- → 200 `{ "received": R }`.
- A connection that drops mid-chunk: the server keeps whatever bytes were fully written; the client asks
  `POST /api/v1/uploads` again (same package_id) to learn `received`, then continues.

`POST /api/v1/uploads/{upload_id}/complete`
- `received != size` → 409 `{"error":"incomplete","received":R}`.
- sha256 mismatch → 422 `sha256_mismatch`; the server discards the partial data (received → 0); client restarts.
- OK → file moved to its final path, 200 `{ "ok": true }`. **Only after this the client deletes its local copy.**

Package contents (informative, v0.0.7). The server never opens or parses a package; it only stores the bytes and checks
size + sha256. A v0.0.7 client's package may additionally contain file versions as `files/<sha256>` entries and the
tables `file_saves` / `file_versions` in its `recorder.db`. This changes nothing on the server: same endpoints, same
checks, a package is still ≤ 4 GiB (the client splits file versions over several packages if needed), and the space is
governed by the existing upload retention (§4.7) and disk alert (§4.8).

---------------------------------------------------------------------------------------------------

## 4. Server-side logic

Time zone: "today", charts and displayed times use `display_utc_offset_min` (platform time, Taipei by default).
Each company has `utc_offset_min` (台灣 480, 日本 540); upload windows are evaluated in company local time.

### 4.1 Device state
`G` (lost grace) = `hb × lostAfter` minutes from the device's effective settings.
- key revoked → `off`, `off_reason:"key_revoked"`; device detached (解綁) → `off`, `off_reason:"unbound"`;
  company disabled → `off`, `off_reason:"company_disabled"`.
- never sent a heartbeat → `off`, `off_reason:"never"`.
- last heartbeat was `shutting_down` → `off`, `off_reason:"shutdown"` (UI: 「正常關機」, or 「今天未開機」 if before today).
- now − last_heartbeat > G → `lost`.
- else `online` with `activity` = last state (`active|idle`).

### 4.2 Today's timeline segments
From heartbeat log (`hb_log(device_id, ts, state)`, kept 15 days). Day = 00:00–24:00 platform time; output up to now.
Between consecutive heartbeats a→b: if b−a ≤ G → segment (a,b] gets b.state (`active|idle`); if a.state is
`shutting_down` → `off`; else `lost`. Before the first heartbeat of the day: `off`, unless the previous heartbeat (yesterday)
is within G and not shutting_down (then continue its state). After the last heartbeat: same rule against now.
Adjacent equal segments are merged. Output `[[start_unix, end_unix, "active|idle|off|lost"], …]`.

### 4.3 The six lights (`perm`, `input`, `shot`, `app`, `url`, `file`)
Each light: `{ "status": "good|warn|crit|idle", "last_ok": unix|null, "count": number|null, "reason": "繁中一句話" }`.
- Device not online → all `idle` (UI label 「無資料」), values from the last heartbeat.
- `perm`: `permissions` null → `good` 「Windows 不需要另外授權」; all true → `good`; any false → `crit` (name which).
- `input`: count_1h.input > 0 → `good`; else `idle` 「最近沒有鍵盤滑鼠動作，人可能不在座位，不算故障。」
- `shot` / `app` / `url` (setting for it turned off → `idle` 「已在設定中關閉」; `in_use` = count_1h.input > 0;
  `stale(x)` = last_ok.input is newer than last_ok.x by more than `silent` minutes (rule threshold, default 15), or x has
  never succeeded):
  - not in_use → `idle`.
  - `shot`: count 0 → `crit`; stale → `crit`; any `screenshot_*` error → `warn`; else `good`.
  - `app`: last_ok.app missing or stale → `crit` (app_switch may legitimately be 0 — it is only displayed);
    any `app_*` error → `warn`; else `good`.
  - `url`: browser_min < 5 and url count 0 → `idle` 「這段時間沒有使用瀏覽器」; count 0 → `crit`;
    browser_min ≥ silent and stale → `crit`; any `url_*` error, or browser_min ≥ 10 and url < browser_min / 5 → `warn`; else `good`.
  Setting keys: shot↔`screenshots`, app↔`appwin`, url↔`url`.
- `file` (v0.0.7, UI 「文件」; `last_ok` = last_ok.file, `count` = count_1h.file_versions, for every status):
  - effective setting `files` false → `idle` 「已在設定中關閉」 (whatever the client reports).
  - `files` true and the heartbeat has no `file_state` (client older than 0.0.7) → `warn` 「軟體版本太舊，不支援文件備份」.
  - by `file_state`: `off` → `warn` 「設定尚未套用」; `paused` → `idle` 「錄製已暫停」; `waiting_consent` → `warn`
    「等待員工同意文件備份」; `scanning` → `good` 「正在盤點文件」; `service_stopped` → `crit` 「文件備份服務沒有在執行」;
    `service_missing` → `crit` 「文件備份服務未安裝」; `no_permission` → `crit` 「缺少「完全磁碟取用權限」（Mac）」;
    `disk_full` → `crit` 「本機空間已滿，只記錄存檔事件」; any other value → `warn` (names the unknown state).
  - `running`: any `file_*` error in errors_1h → `warn` (names each code and count); else `good`
    「最近 1 小時存檔 M 次，備份 N 個版本」 (N = count_1h.file_versions, M = count_1h.file_saves when sent).
  - The reasons above are the start of the text; the server may add a hint for the admin (e.g. which button to press).
  - Keyboard/mouse activity does not matter for this light (people save files at any time).
  - Like the other lights (except `perm`), turning `crit` while online writes an `error` event 「文件異常」. There is no
    alert rule for it (the 7 rules of §4.4 are unchanged); it counts in `needs_attention`.
- `needs_attention` = lost, or any light crit/warn, or app_version < latest_version, or backlog_mb > backlog threshold.

`latest_version` = highest `app_version` seen across all devices (semver compare).

### 4.4 Alerts
Rules (key, default on, severity, threshold options, default threshold):
| key | default | severity | threshold | text |
|---|---|---|---|---|
| `lost` | on | crit | minutes 15/30/60/120, default 30 | 失聯（沒心跳，也沒說要關機）超過 |
| `perm` | on | crit | — (立即) | 權限被關閉 |
| `silent` | on | crit (red light) / warn (yellow) | minutes 5/15/30, default 15 | 有人在用電腦，某一項卻沒記到（紅）或明顯偏少（黃），持續超過 |
| `backlog` | on | warn | MB 200/500/1000, default 500 | 待上傳積壓超過 |
| `quit` | on | warn | — (立即) | 有人用密碼退出軟體 |
| `version` | on | warn | — (開機時) | 版本落後最新版 |
| `noboot` | off | warn | — (每天 18:00 當地) | 上班日整天沒開機 |

Rules are layered like settings: platform layer `all` + optional per-company override (`company:<id>`).
At most one OPEN alert per (device, rule, item). Alerts auto-close when the condition clears
(`closed_reason` e.g. 「10:12 自動恢復」, 「10:06 軟體重新開啟，自動結束」, 「已更新到 0.0.6」), or manually
(「標為已處理」 by a user → `closed_reason` 「<name> 標為已處理」). `quit` closes when the app starts again.
Evaluation runs on every heartbeat and every 30 s in the background. No email/LINE (not in v0.0.6 either).

Besides these per-device rules there is one **server alert**, `disk` (§4.8): not configurable, always on, attached to the
server instead of a device, and visible only to platform admins.

### 4.5 Remote settings — three layers
Layers: `all` (platform defaults, complete object) → `company:<id>` (partial) → `device:<id>` (partial).
Effective = `{...all, ...company, ...device}`. Each saved layer stores `version` = a global counter value taken at save
time; a device's `config_version` = max(version of its three layers). Only platform admins edit `all`.
Saving a layer equal to its parent drops the key (the UI does this; the server also strips keys equal to the parent).

Settings keys (validation is strict; unknown keys → 400):
| key | type | allowed | default |
|---|---|---|---|
| `upInterval` | int minutes | 15, 30, 60, 240, 1440 (1440 = once a day at 18:00 local) | 60 |
| `upWindow` | string | `all` [0–24h), `lunch_night` [0–8h)+[12–13h)+[18–24h), `night` [0–8h)+[18–24h) (local) | `all` |
| `bandwidth` | int Mbps | 1, 2, 5, 10, 0 (= unlimited) | 5 |
| `keepDays` | int | 0, 3, 7, 14 | 3 |
| `hb` | int minutes | 1, 2, 5 | 1 |
| `lostAfter` | int | 3, 5, 10 | 3 |
| `shotGap` | number s | 0.5, 1, 2, 5 | 1 |
| `shotWidth` | int px | 1280, 1600, 1920, 2560 | 1600 |
| `shotQ` | int | 20–95 step 5 | 60 |
| `screenshots` `clicks` `element` `typed` `shortcuts` `appwin` `url` `wintext` `clipboard` `clipContent` `process` | bool | | true |
| `excluded` | string[] | ≤ 50 items, each 1–64 chars | `["1Password","Bitwarden","LastPass","Dashlane","KeePassXC","鑰匙圈存取","認證管理員"]` |
| `files` (v0.0.7) | bool | | false |
| `fileTypes` (v0.0.7) | string[] | ≤ 100 items, each 1–10 chars `[a-z0-9]` (lowercase, no dot), no duplicates; `[]` allowed | `["doc","docx","docm","dot","dotx","rtf","odt","xls","xlsx","xlsm","xlsb","csv","ods","ppt","pptx","pptm","odp"]` |
| `fileBigMB` (v0.0.7) | int MB | 100, 200, 500, 1000 | 500 |
| `fileBigGap` (v0.0.7) | int minutes | 10, 30, 60 | 30 |

File backup keys (v0.0.7): `files` = back up the files employees save (the client still asks the employee to accept the
updated notice first); `fileTypes` = extensions to back up, compared case-insensitively by the client (`report.XLSX`
matches `xlsx`); a file bigger than `fileBigMB` gets a save event every time but at most one stored version per
`fileBigGap` minutes. Values that break a rule (uppercase, a dot, duplicates, other numbers) → 400, nothing is saved.
The admin UI groups extensions into categories (Word 文件, Excel 試算表, …); that grouping is UI-only — the stored and
delivered value is the flat list (UI order: category order, then custom extensions). The server compares lists in order
when it strips keys equal to the parent; the UI also drops a `fileTypes` that has the same extensions as the parent.

Upgrading from v0.0.6: stored layers are kept as they are; the `all` layer gains the four keys from the defaults (a
missing key always means the default). `config_version` is not bumped by the upgrade, so a client must treat a key
missing from its stored config as the default above; the first save that changes any layer sends the full config again.

Upload ticks (client & server "next upload"): minutes-of-day `m = 0, upInterval, 2·upInterval, …` that fall inside the
window; `upInterval = 1440` → a single tick at 18:00 (1080) if inside the window, else the window's first minute.

### 4.6 Events (事件紀錄)
`{ id, at (unix), type, title, text, device_id|null, company_id|null, actor|null }`; types:
`power` (開機 / 正常關機 / 恢復連線), `lost`, `perm`, `password` (用密碼退出 / 重新開啟), `error`, `upload`, `setting`,
`key`, `alert` (告警開始). Upload success is logged as ONE event per company per hour
(「A 公司 5 台完成上傳，共 186 MB」); failures per device. Setting changes record actor + a readable diff
(「M 修改「B 社（日本）」：複製的文字內容 → 關閉」). Visibility: device/company events → that company + platform;
events with company_id null → platform only.

### 4.7 Upload retention (v0.0.6)
- One value for the whole server, set by platform admins only (§5.8): **30 / 90 / 180 / 365 days or 0 = 永久 (forever)**,
  default **180**. Stored in the database (`meta.retention_days`); a server upgraded from v0.0.1 starts at 180.
- Counted by the package's record **`date`** (§3.4), not by when it was uploaded. Today = platform time
  (`display_utc_offset_min`). `keep_from` = today − N days; a package with `date < keep_from` is past retention
  (example: N = 180 on 2026-12-08 → keep_from 2026-06-11; 2026-06-10 is deleted, 2026-06-11 is kept).
- **Daily cleanup at 03:00 platform time** (background loop; if the server was down at 03:00 it runs right after start-up).
  It deletes every complete package past retention — the zip file (and the folders left empty) **and** its `uploads` row.
  Unfinished (`partial`) uploads are not touched (they are dropped after 7 days without progress, as before).
  Changing the setting does not delete anything by itself; the next daily cleanup applies it.
- When the cleanup deleted something it writes ONE event (`type:"upload"`, title 「過期資料清理」, company_id null →
  platform only), e.g. 「依保留天數（180 天）刪除記錄日期在 2026-06-11 之前的 12 包、3.21 GB；現在最早的資料是 2026-06-15」
  (or 「…伺服器上已經沒有上傳資料」). Files that could not be deleted keep their row, are counted in the text and retried
  the next day. A change of the setting writes a `setting` event (company_id null) with the actor.
- Admin download of a day past retention that has nothing left → **410 `expired`** 「已超過保留期，已刪除」 (§5.2).

### 4.8 Server disk alert (v0.0.6)
- `line` = max(**20 GiB**, **10 %** of the disk holding `data_dir`) (GiB; the UI shows it as 「20 GB」).
- free < line → open alert `rule:"disk"`, severity `crit`, title 「伺服器硬碟空間不足」, body with the free space and the line;
  the body is refreshed while it stays open. free ≥ line → closes by itself (`closed_reason` 「HH:MM 空間已恢復（剩 X GB）」).
  Checked every 30 s. Opening writes an `alert` event with company_id and device_id null (platform only).
- Stored in `alerts` with `device_id = company_id = 0` (no device). Company admins never see it (lists, badge, events).
  「標為已處理」 (platform only) suppresses it until the disk has recovered once, like every other alert.
- Uploads are still refused with 507 when the space really runs out (§3.4); the alert is the early warning.

---------------------------------------------------------------------------------------------------

## 5. Admin API — `https://<ip>:<port>/api/admin/…` (used by `web/`)

Conventions
- Session cookie `fde_session` (HttpOnly; Secure; SameSite=Strict; Path=/), 7 days absolute / 24 h idle.
- Every non-GET request must send header `X-FDE-Admin: 1` (CSRF guard) and `Content-Type: application/json`
  (when it has a body). Missing → 403 `csrf`.
- Not logged in → 401 `login_required`. Must change password first → 403 `password_change_required`
  (only `/me`, `/me/password`, `/logout` work). Wrong company → **404** `not_found` (don't reveal existence).
  Platform-only endpoint as company admin → 403 `forbidden`.
- Errors `{ "error": "<code>", "message": "<繁中>" }`. Times are **unix seconds**. IDs are integers except upload ids.
- Roles: `platform` (M; sees everything) and `company` (sees and edits only its `company_id`).
  Every query is filtered server-side by role — the UI hiding things is not enough.

### 5.1 Auth
- `POST /api/admin/login` `{username, password}` → 200 `{user}` + cookie. Wrong → 401 `bad_credentials`.
  Rate limit 10/min per IP; 5 consecutive failures for a username → locked 60 s (429).
- `POST /api/admin/logout` → 200.
- `GET /api/admin/me` → `{ user: {id, username, display_name, role, company_id|null, must_change_password},
  server: {version, display_utc_offset_min}, open_alerts }`
- `POST /api/admin/me/password` `{old_password, new_password}` (new ≥ 8 chars) → 200.
- `GET /api/admin/setup/{token}` (no login) → `{username, display_name, company_name}`; invalid/expired → 404.
- `POST /api/admin/setup/{token}` `{password}` → sets password, logs in (cookie), token consumed → `{user}`.
  Setup links: `https://<public_ip>:<public_port>/#setup/<token>`, valid 7 days, shown once.

### 5.2 Overview & devices
`GET /api/admin/overview` → 
```json
{ "now": 1765093320, "display_utc_offset_min": 480, "latest_version": "0.0.7",
  "thresholds": { "backlog_mb": 500 },            // effective platform backlog threshold (per company in devices[].backlog_threshold_mb)
  "companies": [ { "id": 1, "name": "A 公司", "short": "A 公司（台灣）", "region": "TW", "utc_offset_min": 480 } ],
  "devices": [ DeviceSummary, … ] }
```
`DeviceSummary`:
```json
{ "id": 7, "label": "TW-01", "company_id": 1, "user_name": "陳怡君", "dept": "會計",
  "os": "Windows 11 Pro", "os_family": "windows|macos", "hostname": "ACC-PC01", "app_version": "0.0.7",
  "state": "online|off|lost", "activity": "active|idle|null", "off_reason": "shutdown|never|key_revoked|unbound|company_disabled|null",
  "state_since": unix|null,          // when current state/activity began (閒置 25 分鐘 / 10:48 後沒有心跳)
  "last_heartbeat_at": unix|null, "paused": false,
  "backlog_mb": 42.5|null, "backlog_threshold_mb": 500,
  "today_bytes": 195035136, "avg7_bytes": 252706816,      // avg over the last 7 days excluding today, days with uploads only
  "last_upload_at": unix|null, "next_upload_at": unix|null,  // next only when online
  "lights": { "perm": Light, "input": Light, "shot": Light, "app": Light, "url": Light, "file": Light },   // `file` v0.0.7
  "segments": [[start, end, "active"], …],
  "needs_attention": true }
```
`GET /api/admin/devices/{id}` → DeviceSummary plus:
```json
{ "key": { "id": 3, "tail": "7Q2K", "status": "bound|unused|revoked" } | null,
  "detached_at": unix|null,
  "permissions": { "accessibility": {"ok": true, "since": unix|null}, … } | null,
  "autostart": true|null, "password_set": true|null,
  "settings": { …effective settings… }, "config_version": 12, "config_version_reported": 12,
  "company_utc_offset_min": 480,
  "recent_uploads": [ { "at": unix, "bytes": 44040192, "status": "complete|partial|failed", "note": "…" } ],   // newest first, ≤ 10
  "events_today": [ Event, … ],
  "commands": [ { "id": 5, "kind": "upload_now", "created_at": unix, "created_by": "M", "result_at": unix|null, "ok": true|null, "message": "…" } ],
  "last_heartbeat_raw": { …the JSON body exactly as received… } | null }
```
- `POST /api/admin/devices/{id}/commands` `{kind: "upload_now|recheck|pause|resume"}` → `{id}`; device not online → 409 `device_offline`.
- `GET /api/admin/devices/{id}/package-dates` → `[{ "date": "2026-12-07", "count": 9, "bytes": 195035136 }]` newest first.
- `GET /api/admin/devices/{id}/packages?date=YYYY-MM-DD` → `[{ "upload_id", "package_id", "date", "bytes", "completed_at" }]`.
- `GET /api/admin/devices/{id}/packages/{upload_id}/download` → the zip (`Content-Disposition: attachment`).
- `GET /api/admin/devices/{id}/download?date=YYYY-MM-DD` → one zip (stored, no compression) containing every
  package zip of that day: `<label>_<date>.zip` → `<package_id>.zip`, ….
- v0.0.6: for a `date` past retention (§4.7) with no package left, both `packages?date=` and `download?date=` answer
  **410** `{"error":"expired","message":"已超過保留期，已刪除"}`. A day inside retention without data stays `200 []` /
  `404`. A deleted package's own download link → 404. The UI checks `packages?date=` before starting a download and
  shows the message instead of downloading an error.

### 5.3 Alerts
- `GET /api/admin/alerts?status=open|closed` → `[{ id, scope: "device|server", device_id, device_label, user_name, company_id,
  rule, item|null, severity: "crit|warn", title, body, since, closed_at|null, closed_reason|null }]` (closed: last 30 days).
  `scope:"server"` (v0.0.6, rule `disk`, platform admins only): `device_id`, `device_label`, `user_name`, `company_id` are null.
- `POST /api/admin/alerts/{id}/close` → 200. A server alert as company admin → 404.
- `GET /api/admin/badge` → `{ open_alerts }`.
- `GET /api/admin/alert-rules?scope=all|company:<id>` → `{ scope, editable, rules: [ { key, on, severity, threshold|null,
  options: [..]|null, unit: "min|MB|null", label, note|null, source: "all|company" } ] }`
  (company admins: scope defaults to their company; `all` is readable but `editable:false`).
- `PUT /api/admin/alert-rules?scope=…` `{ rules: { "<key>": { "on": bool, "threshold": n|null }, … } }` → same shape as GET.

### 5.4 Uploads
`GET /api/admin/uploads?range=24h|14d` →
```json
{ "now": unix, "range": "24h",
  "buckets": [ { "start": unix, "end": unix, "by_company": { "1": 195035136, "2": 0 } } ],   // 24 hourly or 14 daily (platform time), oldest first, last = current (partial)
  "devices": [ { "id", "label", "user_name", "company_id", "settings": {"upInterval","upWindow","bandwidth"},
                 "state", "last_upload_at", "next_upload_at", "today_bytes", "backlog_mb", "avg7_bytes" } ],
  "disk": { "total_bytes", "free_bytes", "uploads_bytes", "alert_threshold_bytes", "low", "alert" } }
        // platform: whole server (+ v0.0.6 alert fields, see §5.8); company admin: only uploads_bytes of own company (the rest null/absent)
```

### 5.5 Remote settings
`GET /api/admin/settings` →
```json
{ "editable_all": true,                 // false for company admins
  "layers": { "all": {…complete…}, "company:1": {…partial…}, "device:7": {…partial…} },   // only visible scopes
  "versions": { "all": 10, "company:1": 12 },
  "companies": [ { "id", "short", "utc_offset_min" } ],
  "devices": [ { "id", "label", "user_name", "company_id", "state" } ] }   // attached devices only
```
`POST /api/admin/settings/save` `{ "layers": { "company:1": {…}, "device:7": {…} } }` — each given layer REPLACES that
layer (send `{}` to clear overrides). Validated; keys equal to the parent are dropped; versions bumped; a `setting` event
with the diff is logged. → same shape as GET. Company admin sending `all` or another company → 403/404.

### 5.6 Events
`GET /api/admin/events?type=<type>&device_id=<id>&limit=200&before_id=<id>` → `[{ id, at, type, title, text,
device_id|null, device_label|null, company_id|null, actor|null }]` newest first.

### 5.7 Companies, admins, keys
- `GET /api/admin/companies` → `[{ id, name, short, region, utc_offset_min, prefix, active, created_at, contact_name,
  contact_email, admins: [{id, username, display_name, active, pending_setup}], key_counts: {bound, unused, revoked},
  devices_online, devices_total }]` (company admin → only own).
- `POST /api/admin/companies` (platform) `{ name, region: "TW|JP", prefix?: "TW", contact_name?, contact_email?,
  admin_username, admin_display_name }` → `{ company, admin: {id, username}, setup_link }` (shown once).
  `short` is derived: `name + "（台灣）"` / `name + "（日本）"`; offsets TW 480, JP 540; prefix default = region.
- `PATCH /api/admin/companies/{id}` (platform) `{ name?, contact_name?, contact_email?, active? }`.
  `active:false` → company admins cannot log in, devices get 401 `company_disabled`.
- `POST /api/admin/companies/{id}/admins` (platform) `{ username, display_name }` → `{ admin, setup_link }`.
- `POST /api/admin/admins/{id}/reset` (platform) → `{ setup_link }` (old password and sessions invalidated).
- `GET /api/admin/companies/{id}/keys` → `[Key]`, `Key = { id, company_id, user_name, dept, tail, status: "unused|bound|revoked",
  created_at, created_by, note, device: { id, label, hostname, os_family, state, activity, off_reason, last_heartbeat_at } | null }`
  (`device` = currently bound device; for revoked keys the device it was bound to, if any).
- `POST /api/admin/companies/{id}/keys` `{ user_name, dept? }` → `{ key: Key, connection_code }` (shown once).
- `POST /api/admin/keys/{id}/revoke` → key `revoked`; its device token stops working (401 `key_revoked`).
- `POST /api/admin/keys/{id}/enable` → back to `bound` (device still attached) or `unused`.
- `POST /api/admin/keys/{id}/unbind` → device detached (401 `unbound` for that device), key → `unused` (same key value
  works on a new machine).
- `POST /api/admin/keys/{id}/regenerate` (only `unused`) → `{ key, connection_code }`; old key value stops working.
- `PATCH /api/admin/keys/{id}` `{ user_name?, dept?, note? }`.
All key operations log a `key` event with the actor.

### 5.8 Server info
`GET /api/admin/server` → `{ version, public_ip, public_port, admin_url, fingerprint_b32, fingerprint_hex,
cert_not_after, connection_prefix: "fde://<ip>:<port>", started_at, devices_total, disk, retention, test_hooks }`.
`disk`, `retention` are null and `test_hooks` false for company admins. Platform admins get:
```json
"disk": { "total_bytes": 214748364800, "free_bytes": 16106127360, "uploads_bytes": 9663676416,
          "alert_threshold_bytes": 21474836480,          // max(20 GiB, 10 % of total) — §4.8
          "low": true,                                    // free < alert_threshold_bytes
          "alert": { "id": 41, "since": 1796695200, "severity": "crit" } | null },   // the open disk alert
"retention": {
  "days": 180, "default_days": 180, "options": [30, 90, 180, 365, 0],   // 0 = 永久
  "keep_from": "2026-06-11" | null,          // first record date kept (null = forever)
  "earliest_date": "2026-11-20" | null,      // oldest record date stored now
  "stored": { "packages": 1234, "bytes": 9663676416 },
  "cleanup_time": "03:00", "next_run_at": 1796763600,
  "last_run": { "at", "days", "keep_from", "packages", "bytes", "failed", "earliest_date" } | null,
  "impact": [ { "days": 30, "keep_from": "2026-11-08", "packages": 310, "bytes": 2147483648 }, … ] },  // what each option would delete now
"test_hooks": false
```
`PUT /api/admin/server/retention` (platform; v0.0.6) `{ "days": 30|90|180|365|0 }` → the `retention` object above.
Other values → 400. Logs a `setting` event when the value changes. Company admin → 403.

---------------------------------------------------------------------------------------------------

## 5.9 Status codes not spelled out above
Create endpoints return 200. Regenerate on a non-unused key → 409 `not_unused`; enable on a non-revoked key → 409
`not_revoked`; unbind without a device → 409 `not_bound`. PUT to a completed upload → 409 `already_complete`; a chunk
over 8 MiB → 413 `chunk_too_large` (whole chunk discarded); a chunk that would pass `size` → 400 `too_much_data`
(whole chunk discarded); only a dropped connection keeps a partial chunk. Heartbeat body > 256 KB → 413. A `silent`
alert opens only after the light has been red/yellow for ≥ the rule's minutes; manual 「標為已處理」 suppresses the
same alert until its condition clears once. `GET /api/admin/server` works for company admins (`disk` null).

## 5.10 Test hooks (v0.0.6; only with env `FDE_TEST_HOOKS=1`, platform admins only; otherwise 404)
- `POST /api/admin/test/cleanup` → runs the daily retention cleanup now → `{ at, days, keep_from, packages, bytes, failed, earliest_date }`.
- `POST /api/admin/test/disk` `{ "total_bytes"?: n, "free_bytes"?: n }` → from now on the server uses these numbers instead of
  the real disk (alert, 507 check, server info); `{}` = real numbers again. Evaluates the disk alert at once and answers
  with the `disk` object of §5.8. Lives in memory only (a restart resets it).

## 6. Web UI routes (hash)
`#overview` · `#device/<id>` · `#alerts` · `#uploads` · `#settings[/<scope>]` · `#events` · `#accounts[/<company_id>]`
· `#server` · `#login` · `#setup/<token>` · `#password` (forced change). Static files are served with
`Content-Security-Policy: default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'`
→ no inline `<script>`, no inline event handlers (`onclick=`), no external URLs.
