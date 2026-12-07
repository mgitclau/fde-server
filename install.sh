#!/usr/bin/env bash
# FDE Server installer (Ubuntu 22.04 / 24.04, x86_64 / aarch64)
#
#   curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash
#   curl -fsSL https://raw.githubusercontent.com/mgitclau/fde-server/main/install.sh | sudo bash -s -- --ip 203.0.113.10
#
# Running it again upgrades the binary and keeps config and data.
# Options: see usage() below.

set -euo pipefail

REPO="mgitclau/fde-server"
BIN="/usr/local/bin/fde-server"
CONF_DIR="/etc/fde-server"
CONF="$CONF_DIR/config.toml"
DATA_DIR="/var/lib/fde-server"
UNIT="/etc/systemd/system/fde-server.service"
SVC_USER="fde-server"

IP=""
PORT="443"
VERSION=""
ADMIN_USER="admin"
BINARY=""
UNINSTALL=0
PURGE=0
ASSUME_YES=0
TMP_DIR=""

usage() {
  cat <<'EOF'
用法: install.sh [選項]

  --ip IP            伺服器對外 IP（寫進連線碼）。沒給就自動偵測預設路由的來源 IP
  --port N           監聽埠，預設 443
  --version vX.Y.Z   指定版本，預設最新版
  --admin-user NAME  第一個管理員帳號，預設 admin
  --binary PATH      使用本機的程式檔，不從 GitHub 下載（測試用）
  --uninstall        解除安裝（停止服務、移除程式與 systemd 設定，保留資料與設定）
  --purge            搭配 --uninstall：連同 /var/lib/fde-server、/etc/fde-server 與 fde-server 使用者一併刪除
  -y, --yes          不詢問（stdin 不是終端機時也不會詢問）
  -h, --help         顯示這段說明
EOF
}

log()  { printf '==> %s\n' "$*"; }
warn() { printf '注意: %s\n' "$*" >&2; }
die()  { printf '錯誤: %s\n' "$*" >&2; exit 1; }

cleanup() {
  if [ -n "$TMP_DIR" ] && [ -d "$TMP_DIR" ]; then
    rm -rf "$TMP_DIR"
  fi
}

# matches REGEX STRING: ERE match without a pipe (safe under pipefail)
matches() { grep -Eq "$1" <<<"$2"; }

# true only when we may ask the user something
is_interactive() {
  [ "$ASSUME_YES" -eq 0 ] && [ -t 0 ]
}

# read a key from config.toml (simple "key = value" lines); prints nothing if absent
read_cfg() {
  [ -r "$CONF" ] || return 0
  sed -nE "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*\"?([^\"#[:space:]]*).*/\\1/p" "$CONF" | head -n 1
}

# json_get KEY  (JSON on stdin) -> value of a top-level string/number/null key
json_get() {
  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import sys, json
v = json.load(sys.stdin).get(sys.argv[1])
print("" if v is None else v)' "$1"
  else
    sed -nE "s/.*\"$1\":[[:space:]]*\"?([^\",}]*).*/\\1/p" | head -n 1
  fi
}

# run the fde-server CLI as the service user
as_svc() {
  if command -v runuser >/dev/null 2>&1; then
    runuser -u "$SVC_USER" -- env FDE_CONFIG="$CONF" "$@"
  else
    sudo -u "$SVC_USER" env FDE_CONFIG="$CONF" "$@"
  fi
}

need_value() {
  [ "$2" -ge 2 ] || die "選項 $1 需要一個值（--help 看說明）"
}

parse_args() {
  while [ $# -gt 0 ]; do
    case "$1" in
      --ip)         need_value "$1" $#; IP="$2"; shift 2 ;;
      --ip=*)       IP="${1#*=}"; shift ;;
      --port)       need_value "$1" $#; PORT="$2"; shift 2 ;;
      --port=*)     PORT="${1#*=}"; shift ;;
      --version)    need_value "$1" $#; VERSION="$2"; shift 2 ;;
      --version=*)  VERSION="${1#*=}"; shift ;;
      --admin-user) need_value "$1" $#; ADMIN_USER="$2"; shift 2 ;;
      --admin-user=*) ADMIN_USER="${1#*=}"; shift ;;
      --binary)     need_value "$1" $#; BINARY="$2"; shift 2 ;;
      --binary=*)   BINARY="${1#*=}"; shift ;;
      --uninstall)  UNINSTALL=1; shift ;;
      --purge)      PURGE=1; shift ;;
      -y|--yes)     ASSUME_YES=1; shift ;;
      -h|--help)    usage; exit 0 ;;
      *)            usage >&2; die "不認識的選項：$1" ;;
    esac
  done

  if [ "$PURGE" -eq 1 ] && [ "$UNINSTALL" -eq 0 ]; then
    die "--purge 必須和 --uninstall 一起使用"
  fi
  if [ -n "$IP" ] && ! matches '^([0-9]{1,3}\.){3}[0-9]{1,3}$' "$IP"; then
    die "--ip 必須是 IPv4 位址，例如 203.0.113.10"
  fi
  if ! matches '^[0-9]{1,5}$' "$PORT" || [ "$PORT" -lt 1 ] || [ "$PORT" -gt 65535 ]; then
    die "--port 必須是 1 到 65535 的數字"
  fi
  if [ -n "$VERSION" ] && ! matches '^v[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$' "$VERSION"; then
    die "--version 格式應為 vX.Y.Z，例如 v0.0.1"
  fi
  if ! matches '^[A-Za-z0-9._-]{1,32}$' "$ADMIN_USER"; then
    die "--admin-user 只能用英數字、點、底線、減號（最長 32 字）"
  fi
}

require_root_systemd() {
  [ "$(id -u)" -eq 0 ] || die "請用 root 執行，例如在指令前面加 sudo"
  command -v systemctl >/dev/null 2>&1 && [ -d /run/systemd/system ] \
    || die "這台機器沒有在用 systemd，無法安裝服務"
}

detect_arch() {
  case "$(uname -m)" in
    x86_64|amd64)  ARCH="x86_64" ;;
    aarch64|arm64) ARCH="aarch64" ;;
    *) die "不支援的 CPU 架構：$(uname -m)（只支援 x86_64 與 aarch64）" ;;
  esac
}

detect_ip() {
  command -v ip >/dev/null 2>&1 || return 1
  ip -4 route get 1.1.1.1 2>/dev/null | sed -nE 's/.* src ([0-9.]+).*/\1/p' | head -n 1
}

is_private_ip() {
  matches '^(10\.|127\.|169\.254\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|100\.(6[4-9]|[7-9][0-9]|1[01][0-9]|12[0-7])\.)' "$1"
}

write_unit() {
  # Keep identical to deploy/fde-server.service in the repository.
  cat > "$UNIT" <<'EOF'
[Unit]
Description=FDE Server (backend for FDE Recorder)
Documentation=https://github.com/mgitclau/fde-server
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=fde-server
Group=fde-server
ExecStart=/usr/local/bin/fde-server serve --config /etc/fde-server/config.toml
Restart=always
RestartSec=2
LimitNOFILE=65536

# Bind port 443 without running as root.
AmbientCapabilities=CAP_NET_BIND_SERVICE
CapabilityBoundingSet=CAP_NET_BIND_SERVICE

# Sandboxing: the service may only write to its data directory.
NoNewPrivileges=yes
ProtectSystem=strict
ReadWritePaths=/var/lib/fde-server
ProtectHome=yes
PrivateTmp=yes

[Install]
WantedBy=multi-user.target
EOF
  chmod 0644 "$UNIT"
}

# ---------------------------------------------------------------------------
# uninstall
# ---------------------------------------------------------------------------
do_uninstall() {
  require_root_systemd

  if [ "$PURGE" -eq 1 ] && is_interactive; then
    printf '將永久刪除所有資料（含憑證與上傳檔）。請輸入 yes 確認：'
    local ans=""
    read -r ans || true
    [ "$ans" = "yes" ] || die "已取消"
  fi

  log "停止並停用服務"
  systemctl disable --now fde-server >/dev/null 2>&1 || true
  rm -f "$UNIT" "$BIN"
  systemctl daemon-reload
  systemctl reset-failed fde-server >/dev/null 2>&1 || true

  if [ "$PURGE" -eq 1 ]; then
    local cfg_data
    cfg_data="$(read_cfg data_dir)"
    if [ -n "$cfg_data" ] && [ "$cfg_data" != "$DATA_DIR" ]; then
      warn "設定檔的 data_dir 是 ${cfg_data}，不在預設位置，這個資料夾不會被刪除，請自行處理。"
    fi
    log "刪除資料與設定"
    rm -rf "$DATA_DIR" "$CONF_DIR"
    if id "$SVC_USER" >/dev/null 2>&1; then
      userdel "$SVC_USER" >/dev/null 2>&1 || true
    fi
    if getent group "$SVC_USER" >/dev/null 2>&1; then
      groupdel "$SVC_USER" >/dev/null 2>&1 || true
    fi
    echo
    echo "已解除安裝，資料與設定已全部刪除。"
  else
    echo
    echo "已解除安裝（程式與服務已移除）。"
    echo "資料保留在 ${DATA_DIR}，設定保留在 ${CONF_DIR}。"
    echo "重新安裝會沿用這些資料；要全部刪除請加 --purge。"
  fi
}

# ---------------------------------------------------------------------------
# install / upgrade
# ---------------------------------------------------------------------------
fetch_binary() {
  # sets BIN_SRC to the path of the binary to install
  if [ -n "$BINARY" ]; then
    [ -f "$BINARY" ] || die "找不到 --binary 指定的檔案：$BINARY"
    BIN_SRC="$BINARY"
    return
  fi

  command -v curl >/dev/null 2>&1 || die "需要 curl，請先執行：apt-get install -y curl"
  command -v sha256sum >/dev/null 2>&1 || die "需要 sha256sum（coreutils）"

  local base asset="fde-server-linux-$ARCH"
  if [ -n "$VERSION" ]; then
    base="https://github.com/$REPO/releases/download/$VERSION"
  else
    base="https://github.com/$REPO/releases/latest/download"
  fi

  log "下載 ${asset}（${VERSION:-最新版}）"
  curl -fsSL --retry 3 --retry-delay 2 -o "$TMP_DIR/$asset" "$base/$asset" \
    || die "下載失敗：$base/$asset"
  curl -fsSL --retry 3 --retry-delay 2 -o "$TMP_DIR/SHA256SUMS" "$base/SHA256SUMS" \
    || die "下載失敗：$base/SHA256SUMS"

  log "驗證 SHA-256"
  local line
  line="$(grep -E "[[:space:]]\*?$asset\$" "$TMP_DIR/SHA256SUMS" | head -n 1 || true)"
  [ -n "$line" ] || die "SHA256SUMS 裡找不到 $asset"
  ( cd "$TMP_DIR" && printf '%s\n' "$line" | sha256sum -c - >/dev/null ) \
    || die "SHA-256 驗證失敗，檔案可能損毀或被竄改，已中止"
  BIN_SRC="$TMP_DIR/$asset"
}

ensure_user_and_dirs() {
  if ! getent group "$SVC_USER" >/dev/null 2>&1; then
    groupadd --system "$SVC_USER"
  fi
  if ! id "$SVC_USER" >/dev/null 2>&1; then
    useradd --system --gid "$SVC_USER" --home-dir "$DATA_DIR" --no-create-home \
      --shell /usr/sbin/nologin "$SVC_USER"
  fi
  install -d -o root -g "$SVC_USER" -m 0750 "$CONF_DIR"
  install -d -o "$SVC_USER" -g "$SVC_USER" -m 0750 "$DATA_DIR"
}

write_config_if_absent() {
  if [ -f "$CONF" ]; then
    log "設定檔已存在，保留不動：$CONF"
    if [ -n "$IP" ]; then
      warn "已忽略 --ip / --port，因為設定檔已存在。要修改請編輯 $CONF 後執行 systemctl restart fde-server"
    fi
    return
  fi

  if [ -z "$IP" ]; then
    IP="$(detect_ip || true)"
    [ -n "$IP" ] || die "無法自動偵測 IP，請用 --ip 指定，例如 --ip 203.0.113.10"
    log "自動偵測到的 IP：$IP"
    echo "    （如果這台伺服器在 NAT / 路由器後面，或是雲端主機只有內網位址，"
    echo "      請改用 --ip 指定「對外的公開 IP」，否則電腦上的軟體連不到。）"
    if is_private_ip "$IP"; then
      warn "$IP 是內網位址，外面的電腦通常連不到。確定要用它嗎？不確定請用 --ip 指定公開 IP。"
    fi
    if is_interactive; then
      local ans=""
      printf '使用 %s 嗎？[Y/n] ' "$IP"
      read -r ans || true
      case "$ans" in
        n|N|no|NO)
          printf '請輸入要使用的 IP：'
          read -r IP || true
          matches '^([0-9]{1,3}\.){3}[0-9]{1,3}$' "$IP" || die "IP 格式不正確"
          ;;
      esac
    fi
  fi

  log "寫入設定檔 $CONF"
  (
    umask 027
    cat > "$CONF" <<EOF
public_ip = "$IP"
port      = $PORT
data_dir  = "$DATA_DIR"
EOF
  )
  chown "root:$SVC_USER" "$CONF"
  chmod 0640 "$CONF"
}

wait_for_port() {
  local port host bind
  port="$(read_cfg port)"; port="${port:-443}"
  bind="$(read_cfg bind)"
  host="127.0.0.1"
  if [ -n "$bind" ] && [ "$bind" != "0.0.0.0" ]; then host="$bind"; fi

  for _ in $(seq 1 45); do
    if curl -ksS -o /dev/null --max-time 3 "https://$host:$port/" >/dev/null 2>&1; then
      return 0
    fi
    sleep 1
  done
  echo >&2
  systemctl status fde-server --no-pager -l >&2 || true
  journalctl -u fde-server -n 30 --no-pager >&2 || true
  die "服務在 45 秒內沒有開始回應（port ${port}）。上面是服務狀態與最近的紀錄。"
}

do_install() {
  require_root_systemd
  detect_arch

  local upgrade=0
  if [ -x "$BIN" ] && [ -f "$CONF" ]; then upgrade=1; fi

  TMP_DIR="$(mktemp -d)"
  trap cleanup EXIT

  fetch_binary

  log "安裝程式到 $BIN"
  install -m 0755 -o root -g root "$BIN_SRC" "$BIN.new"
  if ! "$BIN.new" --version >/dev/null 2>&1; then
    rm -f "$BIN.new"
    die "這個程式檔無法在本機執行（架構不符或檔案損毀）"
  fi
  mv -f "$BIN.new" "$BIN"

  ensure_user_and_dirs
  write_config_if_absent

  log "安裝 systemd 服務"
  write_unit
  systemctl daemon-reload
  systemctl enable fde-server >/dev/null 2>&1
  systemctl restart fde-server

  log "等待服務啟動"
  wait_for_port

  # First installation: create the first platform admin when none exists.
  local list_json created_json password="" created_user=""
  list_json="$(as_svc "$BIN" admin list --json)" \
    || die "無法讀取管理員清單（admin list 失敗）"
  if ! matches '"role":[[:space:]]*"platform"' "$list_json"; then
    log "建立第一個管理員：$ADMIN_USER"
    created_json="$(as_svc "$BIN" admin create --username "$ADMIN_USER" --json)" \
      || die "建立管理員失敗（admin create 失敗）"
    created_user="$(printf '%s' "$created_json" | json_get username)"
    password="$(printf '%s' "$created_json" | json_get password)"
    created_user="${created_user:-$ADMIN_USER}"
    [ -n "$password" ] || die "建立管理員後沒有取得一次性密碼，請執行：sudo -u $SVC_USER $BIN admin reset-password --username $ADMIN_USER"
  fi

  local info_json version public_ip public_port fp_b32 fp_hex url
  info_json="$(as_svc "$BIN" info --json || true)"
  version="$(printf '%s' "$info_json" | json_get version)"
  public_ip="$(printf '%s' "$info_json" | json_get public_ip)"
  public_port="$(printf '%s' "$info_json" | json_get public_port)"
  fp_b32="$(printf '%s' "$info_json" | json_get fingerprint_b32)"
  fp_hex="$(printf '%s' "$info_json" | json_get fingerprint_hex)"
  public_ip="${public_ip:-${IP:-$(read_cfg public_ip)}}"
  public_port="${public_port:-$(read_cfg public_port)}"
  public_port="${public_port:-$(read_cfg port)}"
  public_port="${public_port:-$PORT}"
  if [ "$public_port" = "443" ]; then
    url="https://$public_ip"
  else
    url="https://$public_ip:$public_port"
  fi

  local listen_port
  listen_port="$(read_cfg port)"; listen_port="${listen_port:-443}"

  echo
  echo "=================================================================="
  if [ "$upgrade" -eq 1 ]; then
    echo " FDE Server 升級完成${version:+（版本 ${version}）}"
  else
    echo " FDE Server 安裝完成${version:+（版本 ${version}）}"
  fi
  echo "=================================================================="
  echo " 後台網址：  $url"
  if [ -n "$password" ]; then
    echo " 管理員帳號：$created_user"
    echo " 一次性密碼：$password"
    echo "   ※ 這組密碼只會顯示這一次，請現在抄下來；第一次登入時必須改成自己的密碼。"
  else
    echo " 管理員帳號：已存在，這次沒有建立新帳號。"
    echo "   忘記密碼可執行：sudo -u $SVC_USER $BIN admin reset-password --username <帳號>"
  fi
  echo " 憑證指紋：  ${fp_b32:-（執行 $BIN info 查看）}"
  if [ -n "$fp_hex" ]; then
    echo "   SHA-256： $fp_hex"
  fi
  echo
  echo " 接下來："
  echo "  1. 請到防火牆 / 雲端主機的安全群組，開放 TCP ${listen_port}（外面才連得進來）。"
  echo "  2. 第一次用瀏覽器開後台，會出現「不安全」的警告，這是因為使用自簽憑證。"
  echo "     確認網址的 IP 是自己的伺服器後，選「進階」→「繼續前往」即可。"
  echo "  3. 之後建立的連線碼已包含上面的憑證指紋，軟體只會信任這張憑證。"
  echo
  echo " 常用指令："
  echo "  systemctl status fde-server        查看狀態"
  echo "  journalctl -u fde-server -f        查看紀錄"
  echo "  sudo -u $SVC_USER $BIN info        再次顯示網址與指紋"
  echo "=================================================================="
}

main() {
  parse_args "$@"
  # The service user cannot read root's cwd; resolve --binary first, then move away.
  if [ -n "$BINARY" ]; then
    case "$BINARY" in
      /*) ;;
      *) BINARY="$PWD/$BINARY" ;;
    esac
  fi
  cd /
  if [ "$UNINSTALL" -eq 1 ]; then
    do_uninstall
  else
    do_install
  fi
}

main "$@"
