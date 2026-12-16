#!/usr/bin/env bash
# FDE Server end-to-end test (server-plan.md section 7, items 3, 4, 5, 7 plus bad-input checks;
# v0.0.6 adds section 8: upload retention and the server disk alert; v0.0.7 adds section 9: file backup settings
# keys, heartbeat fields and the sixth light `file`).
#
#   tests/e2e.sh [options] <host> <port> <platform-admin-user> <password>
#
# Options:
#   --new-password PW   if the admin still has must_change_password, change it to PW first
#                       (afterwards PW is the account's password -- use it on the next run)
#   --with-lost         also wait ~3.5 minutes to see a silent device turn `lost`
#   --slow              also test the `silent` alert (threshold set to 5 min, waits up to ~7 min)
#   --rate-limit-test   also hammer /enroll to see 429 (burns the per-IP failed-attempt budget; runs last)
#   -h | --help
#
# Env: FDE_SIM  path of the fde-sim binary (default: <repo>/tools/fde-sim/target/release/fde-sim)
#
# Section 8 (v0.0.6: upload retention + server disk alert) needs a server started with FDE_TEST_HOOKS=1 for the
# cleanup / fake-disk checks; without it those checks print one SKIP line (the rest of section 8 still runs).
#
# Output: one "PASS <check>" or "FAIL <check> -- <reason>" line per check, then a summary.
# Exit 0 if everything passed, 1 otherwise. Re-runnable: every object gets a timestamped unique name.
# Needs: bash (3.2+), curl, openssl, python3.

HERE=$(cd "$(dirname "$0")" && pwd)
FDE_SIM=${FDE_SIM:-$HERE/../tools/fde-sim/target/release/fde-sim}

NEWPW=
WITH_LOST=0
SLOW=0
RATE_TEST=0
POS=()
while [ $# -gt 0 ]; do
  case $1 in
    --new-password) NEWPW=$2; shift 2 ;;
    --with-lost) WITH_LOST=1; shift ;;
    --slow) SLOW=1; shift ;;
    --rate-limit-test) RATE_TEST=1; shift ;;
    -h|--help) sed -n '2,24p' "$0"; exit 0 ;;
    *) POS+=("$1"); shift ;;
  esac
done
if [ ${#POS[@]} -ne 4 ]; then
  echo "usage: $0 [--new-password PW] [--with-lost] [--slow] [--rate-limit-test] <host> <port> <platform-admin-user> <password>" >&2
  exit 2
fi
HOST=${POS[0]}; PORT=${POS[1]}; ADMIN_USER=${POS[2]}; ADMIN_PW=${POS[3]}
BASE=https://$HOST:$PORT
TS=$(date +%s)

for tool in curl openssl python3; do
  command -v "$tool" >/dev/null 2>&1 || { echo "missing tool: $tool" >&2; exit 2; }
done
[ -x "$FDE_SIM" ] || { echo "fde-sim not found at $FDE_SIM (build it: cd tools/fde-sim && cargo build --release, or set FDE_SIM)" >&2; exit 2; }

TMP=$(mktemp -d "${TMPDIR:-/tmp}/fde-e2e.XXXXXX")
trap 'rm -rf "$TMP"' EXIT
PJ=$TMP/platform.jar   # platform admin cookie jar
AJ=$TMP/companyA.jar   # company A admin
CJ=$TMP/companyC.jar   # company C admin (disable test)

PASSN=0
FAILN=0
SKIPN=0
HTTP=
BODY=

# ---------------------------------------------------------------------------------------------
# reporting
# ---------------------------------------------------------------------------------------------
pass() { PASSN=$((PASSN + 1)); echo "PASS $1"; }
fail() { FAILN=$((FAILN + 1)); echo "FAIL $1 -- $2"; }
skip() { SKIPN=$((SKIPN + 1)); echo "SKIP $1"; }
section() { echo; echo "== $1"; }
summary() {
  echo
  if [ "$SKIPN" -gt 0 ]; then
    echo "SUMMARY: $PASSN passed, $FAILN failed, $SKIPN skipped (see the SKIP lines)"
  else
    echo "SUMMARY: $PASSN passed, $FAILN failed"
  fi
  [ "$FAILN" -eq 0 ]
}
die() { fail "$1" "$2 (cannot continue)"; summary; exit 1; }

# ---------------------------------------------------------------------------------------------
# JSON helpers (python3)
# ---------------------------------------------------------------------------------------------
# J EXPR [JSON]  -> value of EXPR with the parsed JSON in `d` (strings raw, others as JSON; empty on error)
J() {
  python3 -I -c '
import json, sys
try:
    d = json.loads(sys.argv[2])
    v = eval(sys.argv[1], globals())
except Exception:
    sys.exit(0)
print(v if isinstance(v, str) else json.dumps(v, ensure_ascii=False))
' "$1" "${2-$BODY}"
}
# jt EXPR [JSON] -> exit 0 if EXPR is truthy
jt() {
  python3 -I -c '
import json, sys
try:
    d = json.loads(sys.argv[2])
    v = eval(sys.argv[1], globals())
except Exception:
    sys.exit(1)
sys.exit(0 if v else 1)
' "$1" "${2-$BODY}"
}
# jobj k v k v ... -> JSON object of strings
jobj() {
  python3 -I -c 'import json,sys; a=sys.argv[1:]; print(json.dumps(dict(zip(a[0::2], a[1::2])), ensure_ascii=False))' "$@"
}
# stget FILE EXPR -> evaluates EXPR on the JSON file (`d`)
stget() { J "$2" "$(cat "$1")"; }

# ---------------------------------------------------------------------------------------------
# HTTP helpers
# ---------------------------------------------------------------------------------------------
# req JAR METHOD PATH [JSON]  -> sets HTTP and BODY (headers in $TMP/hdr)
req() {
  local jar=$1 method=$2 path=$3 data=${4-}
  local args=(-sk --max-time 120 -o "$TMP/body" -D "$TMP/hdr" -w '%{http_code}' -X "$method" -b "$jar" -c "$jar")
  [ "$method" != GET ] && args+=(-H 'X-FDE-Admin: 1')
  [ -n "$data" ] && args+=(-H 'Content-Type: application/json' --data-binary "$data")
  HTTP=$(curl "${args[@]}" "$BASE$path")
  BODY=$(cat "$TMP/body" 2>/dev/null)
}
PG() { req "$PJ" GET "$1"; }
PP() { req "$PJ" POST "$1" "${2-}"; }
PPATCH() { req "$PJ" PATCH "$1" "${2-}"; }
PPUT() { req "$PJ" PUT "$1" "${2-}"; }
AG() { req "$AJ" GET "$1"; }
AP() { req "$AJ" POST "$1" "${2-}"; }

# device API with curl: dev METHOD PATH TOKEN [JSON]
dev() {
  local method=$1 path=$2 token=$3 data=${4-}
  local args=(-sk --max-time 60 -o "$TMP/body" -w '%{http_code}' -X "$method")
  [ -n "$token" ] && args+=(-H "Authorization: Bearer $token")
  [ -n "$data" ] && args+=(-H 'Content-Type: application/json' --data-binary "$data")
  retry429 curl "${args[@]}" "$BASE$path"
}
# retry429 CURL...: runs curl, sleeps retry_after_sec and retries on 429 (max 3 times); sets HTTP and BODY
retry429() {
  local n=0 wait
  while :; do
    HTTP=$("$@")
    BODY=$(cat "$TMP/body" 2>/dev/null)
    if [ "$HTTP" != 429 ] || [ "$n" -ge 3 ]; then return 0; fi
    wait=$(J "d['retry_after_sec']")
    case $wait in ''|*[!0-9]*) wait=5 ;; esac
    [ "$wait" -gt 90 ] && return 0
    echo "  (429 rate_limited, sleeping $((wait + 1))s)" >&2
    sleep $((wait + 1))
    n=$((n + 1))
  done
}
# devput PATH TOKEN FILE -> raw bytes body
devput() {
  retry429 curl -sk --max-time 60 -o "$TMP/body" -w '%{http_code}' -X PUT -H "Authorization: Bearer $2" \
    -H 'Content-Type: application/octet-stream' --data-binary "@$3" "$BASE$1"
}

# ---------------------------------------------------------------------------------------------
# assertions
# ---------------------------------------------------------------------------------------------
http_is() { # http_is NAME CODE...
  local name=$1 c
  shift
  for c in "$@"; do
    if [ "$HTTP" = "$c" ]; then pass "$name"; return 0; fi
  done
  fail "$name" "HTTP $HTTP (want $*): ${BODY:0:200}"
  return 1
}
jtrue() { # jtrue NAME EXPR [JSON]
  local name=$1 expr=$2 json=${3-$BODY}
  if jt "$expr" "$json"; then pass "$name"; return 0; fi
  fail "$name" "false: $expr | ${json:0:240}"
  return 1
}
eq() { # eq NAME ACTUAL EXPECTED
  if [ "$2" = "$3" ]; then pass "$1"; return 0; fi
  fail "$1" "got '$2', want '$3'"
  return 1
}
denied() { # denied NAME JAR METHOD PATH [BODY]   -> 403 or 404, never data
  req "$2" "$3" "$4" "${5-}"
  case $HTTP in
    403|404) pass "$1 -> $HTTP" ;;
    *) fail "$1" "HTTP $HTTP (want 403/404): ${BODY:0:160}" ;;
  esac
}
wait_for() { # wait_for SECS CMD...   (poll once a second)
  local secs=$1 i=0
  shift
  while [ "$i" -lt "$secs" ]; do
    if "$@"; then return 0; fi
    sleep 1
    i=$((i + 1))
  done
  "$@"
}

# ---------------------------------------------------------------------------------------------
# fde-sim wrapper
# ---------------------------------------------------------------------------------------------
SOUT=; SERR=; SRC=0; SIMX=0
sim() {
  SOUT=$("$FDE_SIM" "$@" 2>"$TMP/sim.err")
  SRC=$?
  SERR=$(cat "$TMP/sim.err")
}
simx() { # simx NAME WANT_EXIT sim-args...
  local name=$1 want=$2
  shift 2
  sim "$@"
  if [ "$SRC" = "$want" ]; then pass "$name"; SIMX=1; return 0; fi
  fail "$name" "exit $SRC (want $want): ${SOUT:0:240} ${SERR:0:240}"
  SIMX=0
  return 1
}
sim_err_is() { # sim_err_is NAME CODE  (error code inside the printed {"status","body"})
  jtrue "$1" "d['body']['error']=='$2'" "$SOUT"
}

# ---------------------------------------------------------------------------------------------
# fixtures
# ---------------------------------------------------------------------------------------------
KID=; KCODE=; KRAW=
mk_key() { # mk_key COMPANY_ID USER_NAME [DEPT]  -> KID KCODE (host:port rewritten to the tested one) KRAW
  KID=; KCODE=; KRAW=
  PP "/api/admin/companies/$1/keys" "$(jobj user_name "$2" dept "${3:-測試}")"
  if [ "$HTTP" != 200 ]; then
    fail "create key for company $1 ($2)" "HTTP $HTTP ${BODY:0:200}"
    return 1
  fi
  KID=$(J "d['key']['id']")
  KRAW=$(J "d['connection_code']")
  KCODE=$(python3 -I -c 'import re,sys; print(re.sub(r"^fde://[^/]+", "fde://" + sys.argv[2], sys.argv[1]))' "$KRAW" "$HOST:$PORT")
  if [ -z "$KID" ] || [ -z "$KCODE" ]; then
    fail "create key for company $1 ($2)" "no key id / connection_code in ${BODY:0:200}"
    return 1
  fi
  return 0
}

CID=; CADMIN_ID=; CADMIN_USER=; CSETUP=
mk_company() { # mk_company NAME REGION TAG   -> CID CADMIN_ID CADMIN_USER CSETUP(token)
  CID=; CADMIN_ID=; CSETUP=
  CADMIN_USER="e2e${3}${TS}"
  PP /api/admin/companies "$(python3 -I -c '
import json, sys
n, r, u = sys.argv[1:4]
print(json.dumps({"name": n, "region": r, "contact_name": "e2e", "contact_email": "e2e@example.com",
                  "admin_username": u, "admin_display_name": "E2E 管理員 " + u}, ensure_ascii=False))
' "$1" "$2" "$CADMIN_USER")"
  if [ "$HTTP" != 200 ]; then
    fail "create company $1" "HTTP $HTTP ${BODY:0:200}"
    return 1
  fi
  CID=$(J "d['company']['id']")
  CADMIN_ID=$(J "d['admin']['id']")
  local link
  link=$(J "d['setup_link']")
  CSETUP=${link##*/}
  if [ -z "$CID" ] || [ -z "$CSETUP" ]; then
    fail "create company $1" "missing company id / setup_link in ${BODY:0:200}"
    return 1
  fi
  jtrue "company $1: setup_link looks like https://…/#setup/<token>" "d['setup_link'].startswith('https://') and '#setup/' in d['setup_link']" || true
  return 0
}

setup_admin() { # setup_admin TOKEN JAR PASSWORD EXPECT_USERNAME EXPECT_COMPANY_NAME
  req "$2" GET "/api/admin/setup/$1"
  http_is "setup link GET ($4)" 200 && jtrue "setup link GET shows username + company" "d['username']=='$4' and d['company_name']=='$5'"
  req "$2" POST "/api/admin/setup/$1" "$(jobj password "$3")"
  http_is "setup link POST sets password and logs in ($4)" 200
  req "$2" GET "/api/admin/setup/$1"
  http_is "setup link is single use ($4)" 404
}

# ---------------------------------------------------------------------------------------------
# state helpers (platform view)
# ---------------------------------------------------------------------------------------------
dev_get() { PG "/api/admin/devices/$1"; }
alert_state() { # alert_state DEVICE RULE STATUS(open|closed) -> prints count
  PG "/api/admin/alerts?status=$3"
  python3 -I -c '
import json, sys
try:
    d = json.loads(sys.argv[1])
    print(sum(1 for a in d if a.get("device_id") == int(sys.argv[2]) and a.get("rule") == sys.argv[3]))
except Exception:
    print(0)
' "$BODY" "$1" "$2"
}
has_alert() { [ "$(alert_state "$1" "$2" "$3")" -ge 1 ]; }
light_is() { dev_get "$1"; jt "d['lights']['$2']['status']=='$3'"; }
dev_state_is() { dev_get "$1"; jt "d['state']=='$2'"; }

# =============================================================================================
echo "fde e2e: $BASE  admin=$ADMIN_USER  run=$TS  sim=$FDE_SIM"
# =============================================================================================

section "0. platform admin login"
req "$PJ" POST /api/admin/login "$(jobj username "$ADMIN_USER" password "$ADMIN_PW")"
if [ "$HTTP" != 200 ]; then
  die "platform admin login" "HTTP $HTTP ${BODY:0:200}"
fi
pass "platform admin login"
if grep -qi '^set-cookie: *fde_session=' "$TMP/hdr"; then
  c=$(grep -i '^set-cookie: *fde_session=' "$TMP/hdr" | head -1)
  for flag in HttpOnly Secure 'SameSite=Strict' 'Path=/'; do
    if printf '%s' "$c" | grep -qi "$flag"; then pass "session cookie has $flag"; else fail "session cookie has $flag" "$c"; fi
  done
else
  fail "session cookie fde_session is set on login" "$(head -c 300 "$TMP/hdr")"
fi
req "$PJ" GET /api/admin/me
if [ "$(J "d['user']['must_change_password']")" = true ]; then
  PG /api/admin/overview
  http_is "must_change_password blocks other endpoints" 403
  jtrue "…with error password_change_required" "d['error']=='password_change_required'"
  if [ -z "$NEWPW" ]; then
    die "admin $ADMIN_USER must change its password" "re-run with --new-password <PW> (then use PW as the password next time)"
  fi
  PP /api/admin/me/password "$(jobj old_password "$ADMIN_PW" new_password "$NEWPW")"
  http_is "change password at first login" 200 || die "change password" "HTTP $HTTP"
  ADMIN_PW=$NEWPW
  rm -f "$PJ"
  req "$PJ" POST /api/admin/login "$(jobj username "$ADMIN_USER" password "$ADMIN_PW")"
  http_is "login with the new password" 200 || die "login" "after password change"
  echo "NOTE: password of $ADMIN_USER is now the --new-password value."
fi
req "$PJ" GET /api/admin/me
jtrue "/me: platform role, no forced change" "d['user']['role']=='platform' and d['user']['must_change_password']==False and d['user']['company_id'] is None"
jtrue "/me has server.version and open_alerts" "isinstance(d['server']['version'], str) and isinstance(d['open_alerts'], int)"

section "0b. server info, TLS fingerprint, static UI"
PG /api/admin/server
http_is "GET /api/admin/server" 200 || die "server info" "needed for the connection code"
FP=$(J "d['fingerprint_b32']")
jtrue "server: fingerprint_b32 is 26 chars base32" "len(d['fingerprint_b32'])==26 and set(d['fingerprint_b32']) <= set('ABCDEFGHIJKLMNOPQRSTUVWXYZ234567')"
jtrue "server: fingerprint_hex is 32 colon-separated bytes" "len(d['fingerprint_hex'].split(':'))==32"
jtrue "server: connection_prefix is fde://<ip>:<port>" "d['connection_prefix']=='fde://%s:%s' % (d['public_ip'], d['public_port'])"
SERVER_PREFIX=$(J "d['connection_prefix']")
SERVER_HEX=$(J "d['fingerprint_hex']")
echo | openssl s_client -connect "$HOST:$PORT" 2>/dev/null | openssl x509 -outform der >"$TMP/cert.der" 2>/dev/null
LIVE=$(python3 -I -c '
import hashlib, base64, sys
der = open(sys.argv[1], "rb").read()
h = hashlib.sha256(der).digest()
print(base64.b32encode(h[:16]).decode().rstrip("="), ":".join("%02X" % b for b in h))
' "$TMP/cert.der" 2>/dev/null)
eq "fingerprint_b32 equals the certificate really presented on :$PORT" "${LIVE%% *}" "$FP"
eq "fingerprint_hex equals sha256 of the presented certificate" "$(printf '%s' "${LIVE#* }" | tr a-f A-F)" "$(printf '%s' "$SERVER_HEX" | tr a-f A-F)"
UIHDR=$(curl -skI --max-time 20 "$BASE/")
case $UIHDR in HTTP/*" 200"*) pass "GET / serves the admin UI (200)" ;; *) fail "GET / serves the admin UI" "${UIHDR:0:100}" ;; esac
if printf '%s' "$UIHDR" | grep -qi "^content-security-policy:.*default-src 'self'"; then pass "UI has Content-Security-Policy default-src 'self'"; else fail "UI has Content-Security-Policy" "$UIHDR"; fi
code=$(curl -s --max-time 10 -o /dev/null -w '%{http_code}' "http://$HOST:$PORT/" 2>/dev/null)
case $code in 000|301|302|308|400) pass "plain http on the HTTPS port is not served ($code)" ;; *) fail "plain http on the HTTPS port is not served" "HTTP $code" ;; esac
req "$TMP/nojar" GET /api/admin/overview
http_is "not logged in -> 401" 401
jtrue "…error login_required" "d['error']=='login_required'"
req "$TMP/nojar" POST /api/admin/login "$(jobj username "nobody-$TS" password "wrong-password")"
http_is "wrong login -> 401" 401
jtrue "…error bad_credentials" "d['error']=='bad_credentials'"

section "0c. companies A (TW), B (JP), C (TW, disable test) + company admin A"
A_NAME="E2E-A-$TS"; B_NAME="E2E-B-$TS"; C_NAME="E2E-C-$TS"
mk_company "$A_NAME" TW a || die "create company A" "see above"
A_ID=$CID; A_ADMIN_ID=$CADMIN_ID; A_ADMIN_USER=$CADMIN_USER; A_SETUP=$CSETUP
mk_company "$B_NAME" JP b || die "create company B" "see above"
B_ID=$CID; B_ADMIN_ID=$CADMIN_ID; B_ADMIN_USER=$CADMIN_USER
mk_company "$C_NAME" TW c || die "create company C" "see above"
C_ID=$CID; C_ADMIN_USER=$CADMIN_USER; C_SETUP=$CSETUP
PG /api/admin/companies
jtrue "company B is Japanese: offset 540, prefix JP, short = name（日本）" "[c for c in d if c['id']==$B_ID][0]['utc_offset_min']==540 and [c for c in d if c['id']==$B_ID][0]['prefix']=='JP' and [c for c in d if c['id']==$B_ID][0]['short']=='${B_NAME}（日本）'"
jtrue "company A is Taiwanese: offset 480, short = name（台灣）" "[c for c in d if c['id']==$A_ID][0]['utc_offset_min']==480 and [c for c in d if c['id']==$A_ID][0]['short']=='${A_NAME}（台灣）'"
jtrue "company A lists its admin as pending_setup" "[c for c in d if c['id']==$A_ID][0]['admins'][0]['pending_setup']==True"
A_PW="E2e-Pass-$TS"
setup_admin "$A_SETUP" "$AJ" "$A_PW" "$A_ADMIN_USER" "$A_NAME"
req "$AJ" GET /api/admin/me
jtrue "company A admin /me: role company, company_id = A" "d['user']['role']=='company' and d['user']['company_id']==$A_ID and d['user']['must_change_password']==False"
C_PW="E2e-Pass-C-$TS"
setup_admin "$C_SETUP" "$CJ" "$C_PW" "$C_ADMIN_USER" "$C_NAME"

# =============================================================================================
section "3. full client flow via fde-sim run (company A)"
# =============================================================================================
mk_key "$A_ID" "測試用戶-$TS" "會計" || die "key for the flow test" "cannot continue"
K1_ID=$KID; K1_CODE=$KCODE
jtrue "connection code: fde://ip:port/k/AAAA-AAAA-AAAA-AAAA?fp=<26 b32>" "__import__('re').fullmatch(r'fde://[^/:]+:[0-9]+/k/([ABCDEFGHJKMNPQRSTUVWXYZ23456789]{4}-){3}[ABCDEFGHJKMNPQRSTUVWXYZ23456789]{4}\?fp=[A-Z2-7]{26}', d['connection_code'])" "$BODY"
eq "connection code starts with the server's connection_prefix" "$(printf '%s' "$KRAW" | sed 's#/k/.*##')" "$SERVER_PREFIX"
eq "connection code carries the server fingerprint" "${KRAW##*fp=}" "$FP"
jtrue "new key is unused with a 4-char tail" "d['key']['status']=='unused' and len(d['key']['tail'])==4"
sim parse "$KRAW"
jtrue "fde-sim parse reads the code" "d['fp']=='$FP' and d['key_normalized']==__import__('re').sub('-','',d['key'])" "$SOUT"

SF1=$TMP/dev1.json
OUT1=$TMP/pkg1.bin
simx "fde-sim run: enroll, heartbeat, upload (cut + resume), complete, shutdown" 0 \
  run --code "$K1_CODE" --machine "e2e-m1-$TS" --state "$SF1" --size-mb 3 --chunk-mb 1 --interrupt-after-mb 1 --out "$OUT1"
DEV1=; PKG1=; DATE1=; UP1=
if [ "$SIMX" = 1 ]; then
  DEV1=$(J "d['device_id']" "$SOUT"); PKG1=$(J "d['package_id']" "$SOUT"); DATE1=$(J "d['date']" "$SOUT"); UP1=$(J "d['upload']['upload_id']" "$SOUT")
  jtrue "upload was really cut mid-chunk and resumed (final_status complete)" "d['upload']['interrupted']==True and d['upload']['final_status']=='complete' and d['upload']['received_after_interrupt']>=1048576" "$SOUT"
  LABEL1=$(stget "$SF1" "d['device_label']")
  jtrue "enroll gave a device label TW-NN and a complete config" "__import__('re').fullmatch(r'TW-[0-9]{2}', d['device_label']) and d['config']['hb'] in (1,2,5) and 'excluded' in d['config'] and d['utc_offset_min']==480" "$(cat "$SF1")"
else
  die "flow test" "run failed"
fi

dev_get "$DEV1"
http_is "admin: device detail" 200
jtrue "device: user, key bound, os, version, label" "d['user_name']=='測試用戶-$TS' and d['dept']=='會計' and d['key']['status']=='bound' and d['key']['id']==$K1_ID and d['os_family']=='windows' and d['app_version']=='0.0.7' and d['label']=='$LABEL1' and d['company_id']==$A_ID"
jtrue "device: last heartbeat was shutting_down -> off / shutdown" "d['state']=='off' and d['off_reason']=='shutdown'"
jtrue "device: today's segments end in off" "len(d['segments'])>0 and d['segments'][-1][2]=='off'"
jtrue "device: recent_uploads has the complete 3 MB upload" "d['recent_uploads'][0]['status']=='complete' and d['recent_uploads'][0]['bytes']==3145728"
jtrue "device: last_heartbeat_raw is the body as received" "d['last_heartbeat_raw']['state']=='shutting_down' and d['last_heartbeat_raw']['app_version']=='0.0.7'"
jtrue "device: key tail shown equals enroll key_tail" "d['key']['tail']=='$(stget "$SF1" "d['key_tail']")'"
PG /api/admin/overview
jtrue "overview: lists the device and company A" "any(x['id']==$DEV1 for x in d['devices']) and any(c['id']==$A_ID for c in d['companies']) and isinstance(d['latest_version'], str)"

PG "/api/admin/devices/$DEV1/package-dates"
jtrue "package-dates: today's date with count>=1 and bytes>=3 MB" "any(x['date']=='$DATE1' and x['count']>=1 and x['bytes']>=3145728 for x in d)"
PG "/api/admin/devices/$DEV1/packages?date=$DATE1"
jtrue "packages?date: package_id, upload_id and size match" "any(x['package_id']=='$PKG1' and x['upload_id']=='$UP1' and x['bytes']==3145728 for x in d)"
curl -sk --max-time 120 -b "$PJ" -D "$TMP/dl.hdr" -o "$TMP/dl.bin" "$BASE/api/admin/devices/$DEV1/packages/$UP1/download"
if cmp -s "$TMP/dl.bin" "$OUT1"; then pass "package download is byte-identical to what was uploaded"; else fail "package download is byte-identical" "files differ ($(wc -c <"$TMP/dl.bin") vs $(wc -c <"$OUT1") bytes); $(head -1 "$TMP/dl.hdr")"; fi
if grep -qi '^content-disposition: *attachment' "$TMP/dl.hdr"; then pass "package download has Content-Disposition: attachment"; else fail "package download has Content-Disposition: attachment" "$(cat "$TMP/dl.hdr")"; fi
curl -sk --max-time 120 -b "$PJ" -D "$TMP/day.hdr" -o "$TMP/day.zip" "$BASE/api/admin/devices/$DEV1/download?date=$DATE1"
if python3 -I - "$TMP/day.zip" "$PKG1" "$OUT1" <<'PY'
import sys, zipfile
z = zipfile.ZipFile(sys.argv[1])
names = z.namelist()
assert sys.argv[2] + ".zip" in names, names
assert all(i.compress_type == zipfile.ZIP_STORED for i in z.infolist()), "not stored"
assert z.read(sys.argv[2] + ".zip") == open(sys.argv[3], "rb").read(), "content differs"
PY
then pass "day bundle: stored zip containing <package_id>.zip, byte-identical"; else fail "day bundle zip" "$(head -c 200 "$TMP/day.hdr")"; fi
if grep -qi "^content-disposition:.*${LABEL1}_${DATE1}.zip" "$TMP/day.hdr"; then pass "day bundle is named <label>_<date>.zip"; else fail "day bundle is named <label>_<date>.zip" "$(grep -i content-disposition "$TMP/day.hdr")"; fi

# offline device cannot get commands
PP "/api/admin/devices/$DEV1/commands" '{"kind":"upload_now"}'
http_is "command to an offline device -> 409" 409
jtrue "…error device_offline" "d['error']=='device_offline'"

# heartbeat -> online, lights good, then command round trip
simx "heartbeat (normal profile) after the shutdown" 0 heartbeat --state "$SF1" --event app_start
jtrue "heartbeat response: server_time, config_version, heartbeat_sec=60, no config (unchanged), commands list" "d['body']['heartbeat_sec']==60 and 'server_time' in d['body'] and 'config' not in d['body'] and d['body'].get('commands', [])==[]" "$SOUT"
dev_get "$DEV1"
jtrue "device is online / active with the five lights good" "d['state']=='online' and d['activity']=='active' and all(d['lights'][k]['status']=='good' for k in ('perm','input','shot','app','url'))"
jtrue "…and the sixth light (file) idle: file backup is off by default" "d['lights']['file']['status']=='idle' and '已在設定中關閉' in d['lights']['file']['reason']"
PP "/api/admin/devices/$DEV1/commands" '{"kind":"nonsense"}'
http_is "command with an invalid kind -> 400" 400 422
PP "/api/admin/devices/$DEV1/commands" '{"kind":"upload_now"}'
http_is "create command upload_now" 200
CMD1=$(J "d['id']")
simx "next heartbeat" 0 heartbeat --state "$SF1"
jtrue "heartbeat carries the command (id, kind, created_at)" "any(c['id']==$CMD1 and c['kind']=='upload_now' and c['created_at'].endswith('Z') for c in d['body']['commands'])" "$SOUT"
simx "command-result ok" 0 command-result --state "$SF1" --id "$CMD1" --ok true --message "已上傳 3 包，共 42 MB"
dev_get "$DEV1"
jtrue "device detail shows the command result (ok, message, result_at, created_by)" "any(c['id']==$CMD1 and c['ok']==True and c['message']=='已上傳 3 包，共 42 MB' and c['result_at'] and c['created_by'] for c in d['commands'])"
simx "heartbeat after the result" 0 heartbeat --state "$SF1"
jtrue "the command is gone from the next heartbeat" "all(c['id']!=$CMD1 for c in d['body'].get('commands', []))" "$SOUT"
PP "/api/admin/devices/$DEV1/commands" '{"kind":"recheck"}'
CMD2=$(J "d['id']")
simx "heartbeat picks up a second command" 0 heartbeat --state "$SF1"
jtrue "…recheck is delivered" "any(c['id']==$CMD2 and c['kind']=='recheck' for c in d['body']['commands'])" "$SOUT"
simx "command-result ok=false" 0 command-result --state "$SF1" --id "$CMD2" --ok false --message "失敗測試"
dev_get "$DEV1"
jtrue "failed result is recorded (ok false)" "any(c['id']==$CMD2 and c['ok']==False and c['message']=='失敗測試' for c in d['commands'])"
sim command-result --state "$SF1" --id 99999999 --ok true
eq "command-result for an unknown command id -> 404 (sim exit 1)" "$SRC/$(J "d['status']" "$SOUT")" "1/404"

# settings: platform change bumps config_version, the next heartbeat returns config
PG /api/admin/settings
http_is "admin: GET /settings" 200
jtrue "settings: platform sees editable_all, layers.all complete, versions, companies, devices" "d['editable_all']==True and 'excluded' in d['layers']['all'] and 'all' in d['versions'] and any(x['id']==$DEV1 for x in d['devices'])"
ALL_KEEP=$(J "d['layers']['all']['keepDays']")
ALL_SHOTQ=$(J "d['layers']['all']['shotQ']")
CV0=$(stget "$SF1" "d['config_version']")
NEWKEEP=7; [ "$ALL_KEEP" = 7 ] && NEWKEEP=14
PP /api/admin/settings/save "{\"layers\":{\"device:$DEV1\":{\"keepDays\":$NEWKEEP}}}"
http_is "settings save device layer" 200
jtrue "…response shows the layer" "d['layers']['device:$DEV1']['keepDays']==$NEWKEEP"
simx "heartbeat after the settings change" 0 heartbeat --state "$SF1"
jtrue "heartbeat returns bumped config_version and the new effective config" "d['body']['config_version']>$CV0 and d['body']['config']['keepDays']==$NEWKEEP and 'hb' in d['body']['config'] and 'excluded' in d['body']['config']" "$SOUT"
CV1=$(J "d['body']['config_version']" "$SOUT")
simx "heartbeat again" 0 heartbeat --state "$SF1"
jtrue "no config when config_version is unchanged" "'config' not in d['body'] and d['body']['config_version']==$CV1" "$SOUT"
dev_get "$DEV1"
jtrue "device detail: settings, config_version and config_version_reported follow" "d['settings']['keepDays']==$NEWKEEP and d['config_version']==$CV1 and d['config_version_reported']==$CV1"
PG /api/admin/events?type=setting
jtrue "events: a 'setting' event with actor was logged" "len(d)>=1 and d[0]['type']=='setting' and d[0]['actor']"
PP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{\"shotQ\":50}}}"
http_is "settings save company layer" 200
simx "heartbeat after the company layer change" 0 heartbeat --state "$SF1"
jtrue "company layer reaches the device (shotQ 50, keepDays still $NEWKEEP)" "d['body']['config']['shotQ']==50 and d['body']['config']['keepDays']==$NEWKEEP and d['body']['config_version']>$CV1" "$SOUT"
PP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{},\"device:$DEV1\":{}}}"
http_is "settings save: clear both layers with {}" 200
simx "heartbeat after clearing" 0 heartbeat --state "$SF1"
jtrue "cleared layers fall back to platform defaults" "d['body']['config']['keepDays']==$ALL_KEEP and d['body']['config']['shotQ']==$ALL_SHOTQ" "$SOUT"
for bad in '{"bogus":1}' '{"hb":7}' '{"upInterval":"x"}' '{"shotQ":23}' '{"excluded":"a"}' '{"keepDays":-1}'; do
  PP /api/admin/settings/save "{\"layers\":{\"device:$DEV1\":$bad}}"
  http_is "settings validation rejects $bad -> 400" 400
done
PP /api/admin/settings/save "{\"layers\":{\"all\":{\"hb\":7}}}"
http_is "settings validation rejects all:{hb:7} -> 400" 400
PP /api/admin/settings/save "{\"layers\":{\"device:$DEV1\":{\"keepDays\":$NEWKEEP,\"hb\":2}}}"
http_is "settings save with two keys" 200
simx "heartbeat" 0 heartbeat --state "$SF1"
jtrue "hb=2 gives heartbeat_sec=120" "d['body']['heartbeat_sec']==120 and d['body']['config']['hb']==2" "$SOUT"
PP /api/admin/settings/save "{\"layers\":{\"device:$DEV1\":{}}}"
simx "heartbeat (back to default)" 0 heartbeat --state "$SF1"
jtrue "heartbeat_sec back to hb*60" "d['body']['heartbeat_sec']==d['body']['config']['hb']*60" "$SOUT"

# =============================================================================================
section "state logic: shutdown, idle, no-shots, perm-off, password_quit"
# =============================================================================================
simx "heartbeat shutting_down (system_shutdown)" 0 heartbeat --state "$SF1" --kind shutting_down --reason system_shutdown
dev_get "$DEV1"
jtrue "state: shutting_down -> off / shutdown" "d['state']=='off' and d['off_reason']=='shutdown'"
jtrue "state: every light is idle (no data) when off" "all(d['lights'][k]['status']=='idle' for k in d['lights'])"
PG /api/admin/overview
jtrue "overview agrees (off / shutdown)" "[x for x in d['devices'] if x['id']==$DEV1][0]['state']=='off' and [x for x in d['devices'] if x['id']==$DEV1][0]['off_reason']=='shutdown'"
simx "heartbeat idle profile" 0 heartbeat --state "$SF1" --profile idle
dev_get "$DEV1"
jtrue "state: idle heartbeat -> online / idle, input light idle (not a fault)" "d['state']=='online' and d['activity']=='idle' and d['lights']['input']['status']=='idle'"
simx "heartbeat no-shots profile" 0 heartbeat --state "$SF1" --profile no-shots
dev_get "$DEV1"
jtrue "state: screenshot count 0 while typing -> shot light crit, input good" "d['lights']['shot']['status']=='crit' and d['lights']['input']['status']=='good' and d['needs_attention']==True"
simx "heartbeat normal again" 0 heartbeat --state "$SF1"
dev_get "$DEV1"
jtrue "state: shot light good again after normal heartbeat" "d['lights']['shot']['status']=='good'"
# (the `silent` alert itself only opens after the light persisted >= threshold minutes: see --slow at the end)

mk_key "$A_ID" "權限測試-$TS" "IT" || die "key for perm test" "x"
SF_PERM=$TMP/devperm.json
simx "enroll a macOS device" 0 enroll --code "$KCODE" --machine "e2e-mac-$TS" --state "$SF_PERM" --os-family macos --hostname "MAC-$TS"
DEV_PERM=$(stget "$SF_PERM" "d['device_id']")
simx "heartbeat macOS, all permissions granted" 0 heartbeat --state "$SF_PERM"
light_is "$DEV_PERM" perm good && pass "perm light good when all permissions are granted" || fail "perm light good when all permissions are granted" "${BODY:0:300}"
simx "heartbeat perm-off (screen_recording=false)" 0 heartbeat --state "$SF_PERM" --profile perm-off --event perm_changed --detail "screen_recording off"
dev_get "$DEV_PERM"
jtrue "state: perm-off -> perm light crit, reason mentions the missing permission" "d['lights']['perm']['status']=='crit' and d['lights']['perm']['reason'] and d['permissions']['screen_recording']['ok']==False and d['os_family']=='macos'"
perm_open() { has_alert "$DEV_PERM" perm open; }
if wait_for 40 perm_open; then pass "alert: perm opened"; else fail "alert: perm opened" "none open for device $DEV_PERM"; fi
PG "/api/admin/alerts?status=open"
jtrue "alert perm is crit with title/body/since" "any(a['device_id']==$DEV_PERM and a['rule']=='perm' and a['severity']=='crit' and a['title'] and a['since'] for a in d)"
PG "/api/admin/events?type=perm&device_id=$DEV_PERM"
jtrue "events: a 'perm' event for the device" "len(d)>=1"
simx "heartbeat macOS with permissions restored" 0 heartbeat --state "$SF_PERM"
perm_closed() { [ "$(alert_state "$DEV_PERM" perm open)" = 0 ]; }
if wait_for 40 perm_closed; then pass "alert: perm closes when permissions are back"; else fail "alert: perm closes" "still open"; fi

mk_key "$A_ID" "退出測試-$TS" "IT" || die "key for quit test" "x"
SF_Q=$TMP/devquit.json
simx "enroll device for password_quit" 0 enroll --code "$KCODE" --machine "e2e-q-$TS" --state "$SF_Q"
DEV_Q=$(stget "$SF_Q" "d['device_id']")
simx "heartbeat active" 0 heartbeat --state "$SF_Q"
simx "heartbeat shutting_down reason password_quit + event" 0 heartbeat --state "$SF_Q" --kind shutting_down --reason password_quit --event password_quit
dev_get "$DEV_Q"
jtrue "state: password_quit is a shutdown too (off / shutdown)" "d['state']=='off' and d['off_reason']=='shutdown'"
quit_open() { has_alert "$DEV_Q" quit open; }
if wait_for 40 quit_open; then pass "alert: quit opened after password_quit"; else fail "alert: quit opened after password_quit" "none open"; fi
PG "/api/admin/alerts?status=open"
jtrue "alert quit is a warn" "any(a['device_id']==$DEV_Q and a['rule']=='quit' and a['severity']=='warn' for a in d)"
PG "/api/admin/events?type=password&device_id=$DEV_Q"
jtrue "events: a 'password' event for the device" "len(d)>=1 and d[0]['device_id']==$DEV_Q"
simx "app starts again (heartbeat active + app_start)" 0 heartbeat --state "$SF_Q" --event app_start
quit_closed() { [ "$(alert_state "$DEV_Q" quit open)" = 0 ]; }
if wait_for 40 quit_closed; then pass "alert: quit closes when the app is started again"; else fail "alert: quit closes when the app is started again" "still open"; fi
PG /api/admin/events?limit=5
jtrue "events: ?limit=5 returns at most 5, newest first" "len(d)<=5 and all(d[i]['at']>=d[i+1]['at'] for i in range(len(d)-1))"
PG /api/admin/badge
jtrue "badge: open_alerts is a number" "isinstance(d['open_alerts'], int)"
PG "/api/admin/alert-rules?scope=all"
jtrue "alert-rules: platform sees 7 rules incl. lost/perm/silent/backlog/quit/version/noboot" "d['editable']==True and set(r['key'] for r in d['rules'])>={'lost','perm','silent','backlog','quit','version','noboot'}"
jtrue "alert-rules: each rule has on/severity/label/source; lost/silent/backlog have thresholds with options" "all(k in r for r in d['rules'] for k in ('on','severity','label','source')) and all({r['key']:r for r in d['rules']}[k]['threshold'] in {r['key']:r for r in d['rules']}[k]['options'] for k in ('lost','silent','backlog'))"

if [ "$WITH_LOST" = 1 ]; then
  mk_key "$A_ID" "失聯測試-$TS" "IT" || die "key for lost test" "x"
  SF_L=$TMP/devlost.json
  simx "enroll device for the lost test" 0 enroll --code "$KCODE" --machine "e2e-lost-$TS" --state "$SF_L"
  DEV_L=$(stget "$SF_L" "d['device_id']")
  simx "heartbeat" 0 heartbeat --state "$SF_L"
  echo "…waiting 200 s (hb 1 min x lostAfter 3) for the device to be reported lost"
  sleep 200
  dev_get "$DEV_L"
  jtrue "state: no heartbeat for > hb*lostAfter and no shutdown -> lost" "d['state']=='lost' and d['state_since']"
  simx "heartbeat resumes" 0 heartbeat --state "$SF_L"
  dev_state_is "$DEV_L" online && pass "state: back online after a heartbeat" || fail "state: back online after a heartbeat" "${BODY:0:200}"
fi

# =============================================================================================
section "4. keys: bound elsewhere, revoke, enable, unbind, regenerate"
# =============================================================================================
mk_key "$A_ID" "金鑰測試-$TS" "營業" || die "key for key tests" "x"
K2_ID=$KID; K2_CODE=$KCODE
SF2=$TMP/dev2.json; SF2B=$TMP/dev2b.json
simx "enroll key from machine 1" 0 enroll --code "$K2_CODE" --machine "e2e-m2a-$TS" --state "$SF2"
DEV2=$(stget "$SF2" "d['device_id']"); LABEL2=$(stget "$SF2" "d['device_label']")
simx "same key from a second machine -> 409 key_bound_elsewhere (exit 11)" 11 enroll --code "$K2_CODE" --machine "e2e-m2b-$TS" --state "$SF2B"
sim_err_is "…error code key_bound_elsewhere" key_bound_elsewhere
[ ! -f "$SF2B" ] && pass "…and no state file / token was issued for machine 2" || fail "…no token issued for machine 2" "state file exists"
cp "$SF2" "$TMP/dev2-oldtoken.json"
simx "re-enroll the same key from the same machine (token rotation)" 0 enroll --code "$K2_CODE" --machine "e2e-m2a-$TS" --state "$SF2"
eq "…same device id after re-enroll" "$(stget "$SF2" "d['device_id']")" "$DEV2"
[ "$(stget "$SF2" "d['token']")" != "$(stget "$TMP/dev2-oldtoken.json" "d['token']")" ] && pass "…token was rotated" || fail "…token was rotated" "same token"
simx "old token no longer works (exit 14)" 14 heartbeat --state "$TMP/dev2-oldtoken.json"
sim_err_is "…error invalid_token" invalid_token
simx "new token works" 0 heartbeat --state "$SF2"

PP "/api/admin/keys/$K2_ID/revoke"
http_is "revoke key" 200
simx "heartbeat after revoke -> 401 (exit 14)" 14 heartbeat --state "$SF2"
sim_err_is "…error key_revoked" key_revoked
simx "enroll revoked key (same machine) -> 403 (exit 12)" 12 enroll --code "$K2_CODE" --machine "e2e-m2a-$TS" --state "$TMP/x1.json"
sim_err_is "…error key_revoked" key_revoked
simx "enroll revoked key (other machine) -> 403 (exit 12)" 12 enroll --code "$K2_CODE" --machine "e2e-m2b-$TS" --state "$TMP/x2.json"
dev_get "$DEV2"
jtrue "revoked: device is off / key_revoked" "d['state']=='off' and d['off_reason']=='key_revoked' and d['key']['status']=='revoked'"
PG "/api/admin/companies/$A_ID/keys"
jtrue "keys list: status revoked, device still shown" "[k for k in d if k['id']==$K2_ID][0]['status']=='revoked' and [k for k in d if k['id']==$K2_ID][0]['device']['id']==$DEV2"
PP "/api/admin/keys/$K2_ID/enable"
http_is "enable key" 200
simx "heartbeat works again after enable" 0 heartbeat --state "$SF2"
PG "/api/admin/companies/$A_ID/keys"
jtrue "keys list: back to bound" "[k for k in d if k['id']==$K2_ID][0]['status']=='bound'"

PP "/api/admin/keys/$K2_ID/regenerate"
http_is "regenerate on a BOUND key is refused -> 409" 409
jtrue "…error not_unused" "d['error']=='not_unused'"
PP "/api/admin/keys/$K2_ID/unbind"
http_is "unbind key" 200
simx "heartbeat of the old device after unbind -> 401 (exit 14)" 14 heartbeat --state "$SF2"
sim_err_is "…error unbound" unbound
dev_get "$DEV2"
jtrue "unbound: old device is off / unbound with detached_at" "d['state']=='off' and d['off_reason']=='unbound' and d['detached_at']"
PG "/api/admin/companies/$A_ID/keys"
jtrue "key is unused again, no device" "[k for k in d if k['id']==$K2_ID][0]['status']=='unused' and [k for k in d if k['id']==$K2_ID][0]['device'] is None"
SF2C=$TMP/dev2c.json
simx "same key on a NEW machine works" 0 enroll --code "$K2_CODE" --machine "e2e-m2c-$TS" --state "$SF2C"
DEV2C=$(stget "$SF2C" "d['device_id']")
[ "$DEV2C" != "$DEV2" ] && pass "…it is a new device (id $DEV2C != $DEV2)" || fail "…it is a new device" "same id"
[ "$(stget "$SF2C" "d['device_label']")" != "$LABEL2" ] && pass "…with a new label ($(stget "$SF2C" "d['device_label']") != $LABEL2)" || fail "…with a new label" "same label $LABEL2"
simx "new device heartbeat" 0 heartbeat --state "$SF2C"
simx "old device is still refused" 14 heartbeat --state "$SF2"
PG "/api/admin/companies/$A_ID/keys"
jtrue "key is bound to the new device" "[k for k in d if k['id']==$K2_ID][0]['status']=='bound' and [k for k in d if k['id']==$K2_ID][0]['device']['id']==$DEV2C"

mk_key "$A_ID" "重新產生-$TS" "營業" || die "key for regenerate" "x"
K3_ID=$KID; K3_OLD=$KCODE; K3_OLDRAW=$KRAW
PG "/api/admin/companies/$A_ID/keys"
K3_OLDTAIL=$(J "[k for k in d if k['id']==$K3_ID][0]['tail']")
PP "/api/admin/keys/$K3_ID/regenerate"
http_is "regenerate an unused key" 200
K3_NEWRAW=$(J "d['connection_code']")
K3_NEW=$(python3 -I -c 'import re,sys; print(re.sub(r"^fde://[^/]+", "fde://" + sys.argv[2], sys.argv[1]))' "$K3_NEWRAW" "$HOST:$PORT")
[ "$K3_NEWRAW" != "$K3_OLDRAW" ] && pass "…a different connection code" || fail "…a different connection code" "identical"
PG "/api/admin/companies/$A_ID/keys"
jtrue "…key tail follows the new key (was $K3_OLDTAIL)" "[k for k in d if k['id']==$K3_ID][0]['tail']==__import__('re').search(r'/k/([^?]+)', '$K3_NEWRAW').group(1).replace('-','')[-4:] and [k for k in d if k['id']==$K3_ID][0]['status']=='unused'"
eq "…fingerprint unchanged" "${K3_NEWRAW##*fp=}" "$FP"
simx "OLD code after regenerate -> 404 (exit 13)" 13 enroll --code "$K3_OLD" --machine "e2e-m3a-$TS" --state "$TMP/x3.json"
sim_err_is "…error key_not_found" key_not_found
simx "NEW code works" 0 enroll --code "$K3_NEW" --machine "e2e-m3b-$TS" --state "$TMP/dev3.json"
PPATCH "/api/admin/keys/$K3_ID" "$(jobj user_name "改名-$TS" dept "財務" note "e2e note")"
http_is "PATCH key (user_name, dept, note)" 200
PG "/api/admin/companies/$A_ID/keys"
jtrue "…reflected in the key list; device user name follows" "[k for k in d if k['id']==$K3_ID][0]['user_name']=='改名-$TS' and [k for k in d if k['id']==$K3_ID][0]['note']=='e2e note'"
PG /api/admin/events?type=key
jtrue "events: key operations (revoke/enable/unbind/regenerate) are logged with an actor" "len([e for e in d if e['actor']])>=4"
simx "a key that was never issued -> 404 (exit 13)" 13 enroll --code "fde://$HOST:$PORT/k/ZZZZ-ZZZZ-ZZZZ-ZZZZ?fp=$FP" --machine "e2e-nokey-$TS" --state "$TMP/x4.json"

# =============================================================================================
section "5. wrong certificate fingerprint -> the client refuses and sends nothing"
# =============================================================================================
mk_key "$A_ID" "指紋測試-$TS" "IT" || die "key for fp test" "x"
K4_ID=$KID; K4_CODE=$KCODE
BADFP1=AAAAAAAAAAAAAAAAAAAAAAAAAA
BADFP2=$(python3 -I -c 'import sys; f=sys.argv[1]; print(("B" if f[0]=="A" else "A")+f[1:])' "$FP")
# the last base32 char of a 16-byte value only has 3 significant bits: stay canonical (A E I M Q U Y 4)
BADFP3=$(python3 -I -c 'import sys; f=sys.argv[1]; print(f[:-1]+("E" if f[-1]=="A" else "A"))' "$FP")
for bf in "$BADFP1" "$BADFP2" "$BADFP3"; do
  BADCODE=${K4_CODE%%fp=*}fp=$bf
  simx "enroll with fp=$bf -> exit 20" 20 enroll --code "$BADCODE" --machine "e2e-fp-$TS" --state "$TMP/fpbad.json"
  case "$SOUT$SERR" in *指紋不符*) pass "…message says 指紋不符" ;; *) fail "…message says 指紋不符" "${SOUT:0:200} ${SERR:0:200}" ;; esac
done
[ ! -f "$TMP/fpbad.json" ] && pass "…no state file written" || fail "…no state file written" "exists"
PG "/api/admin/companies/$A_ID/keys"
jtrue "the key is still unused: the refused client never sent the enroll request" "[k for k in d if k['id']==$K4_ID][0]['status']=='unused'"
python3 -I -c '
import json, sys
d = json.load(open(sys.argv[1])); d["fp"] = sys.argv[3]; json.dump(d, open(sys.argv[2], "w"))
' "$SF1" "$TMP/dev1-badfp.json" "$BADFP1"
simx "heartbeat with a tampered pinned fp -> exit 20" 20 heartbeat --state "$TMP/dev1-badfp.json"
simx "upload with a tampered pinned fp -> exit 20" 20 upload --state "$TMP/dev1-badfp.json" --size-mb 1
simx "the right fp still works on that key" 0 enroll --code "$K4_CODE" --machine "e2e-fp-$TS" --state "$TMP/fpgood.json"

# =============================================================================================
section "bad input: uploads, CSRF, auth, body size"
# =============================================================================================
TOKEN1=$(stget "$SF1" "d['token']")
simx "heartbeat before the bad-input tests (device online)" 0 heartbeat --state "$SF1"
dev POST /api/v1/heartbeat "" '{"state":"active"}'
http_is "device API without a token -> 401" 401
dev POST /api/v1/heartbeat "fdt_$(printf 'x%.0s' $(seq 1 43))" '{"state":"active"}'
http_is "device API with a made-up token -> 401" 401
jtrue "…error invalid_token" "d['error']=='invalid_token'"
dev POST /api/v1/heartbeat "$TOKEN1" 'this is not json'
http_is "heartbeat with a broken JSON body -> 400" 400 422
dev POST /api/v1/heartbeat "$TOKEN1" '{"app_version":"0.0.6"}'
http_is "heartbeat without state -> 400" 400 422
python3 -I -c 'import json; print(json.dumps({"state":"active","events":[{"at":"x","type":"error","detail":"a"*300000}]}))' >"$TMP/big.json"
HTTP=$(curl -sk --max-time 60 -o "$TMP/body" -w '%{http_code}' -X POST -H "Authorization: Bearer $TOKEN1" -H 'Content-Type: application/json' --data-binary "@$TMP/big.json" "$BASE/api/v1/heartbeat"); BODY=$(cat "$TMP/body")
http_is "JSON body over 256 KB -> 413" 413
dev POST /api/v1/enroll "" '{"key":"AAAA","machine_id_hash":"x"}'
case $HTTP in 400|404|422) pass "enroll with a malformed key / hash -> $HTTP" ;; *) fail "enroll with a malformed key / hash" "HTTP $HTTP ${BODY:0:160}" ;; esac

printf '0123456789' >"$TMP/ten.bin"
SHA10=$(python3 -I -c 'import hashlib; print(hashlib.sha256(b"0123456789").hexdigest())')
PKGB="bad-$TS"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"bad id!","date":"2026-12-07","size":10,"sha256":"'"$SHA10"'"}'
http_is "uploads: package_id with illegal characters -> 400" 400 422
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"big-'"$TS"'","date":"2026-12-07","size":5368709120,"sha256":"'"$SHA10"'"}'
http_is "uploads: size > 4 GiB -> 413 too_large" 413
jtrue "…error too_large" "d['error']=='too_large'"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"'"$PKGB"'","date":"2026-12-07","size":10,"sha256":"'"$SHA10"'"}'
http_is "uploads: create small upload" 200
UPB=$(J "d['upload_id']")
jtrue "…received 0, partial, max_chunk 8 MiB, upload_id 32 hex" "d['received']==0 and d['status']=='partial' and d['max_chunk']==8388608 and __import__('re').fullmatch(r'[0-9a-f]{32}', d['upload_id'])"
devput "/api/v1/uploads/$UPB?offset=5" "$TOKEN1" "$TMP/ten.bin"
http_is "PUT with a wrong offset -> 409" 409
jtrue "…offset_mismatch with received=0" "d['error']=='offset_mismatch' and d['received']==0"
python3 -I -c 'print("x"*20, end="")' >"$TMP/twenty.bin"
devput "/api/v1/uploads/$UPB?offset=0" "$TOKEN1" "$TMP/twenty.bin"
http_is "PUT past the declared size -> 400 too_much_data" 400
jtrue "…error too_much_data" "d['error']=='too_much_data'"
printf '0123' >"$TMP/four.bin"
devput "/api/v1/uploads/$UPB?offset=0" "$TOKEN1" "$TMP/four.bin"
http_is "PUT first 4 bytes" 200
jtrue "…received 4" "d['received']==4"
devput "/api/v1/uploads/$UPB?offset=0" "$TOKEN1" "$TMP/four.bin"
http_is "PUT the same offset again -> 409" 409
jtrue "…offset_mismatch received=4" "d['error']=='offset_mismatch' and d['received']==4"
dev POST "/api/v1/uploads/$UPB/complete" "$TOKEN1" '{}'
http_is "complete with received != size -> 409" 409
jtrue "…error incomplete, received=4" "d['error']=='incomplete' and d['received']==4"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"'"$PKGB"'","date":"2026-12-07","size":11,"sha256":"'"$SHA10"'"}'
http_is "same package_id, different size -> 409" 409
jtrue "…error package_conflict" "d['error']=='package_conflict'"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"'"$PKGB"'","date":"2026-12-07","size":10,"sha256":"'"$SHA10"'"}'
http_is "same package_id + size + sha resumes" 200
jtrue "…same upload_id, received 4" "d['upload_id']=='$UPB' and d['received']==4"
printf '456789' >"$TMP/six.bin"
devput "/api/v1/uploads/$UPB?offset=4" "$TOKEN1" "$TMP/six.bin"
http_is "PUT the rest" 200
dev POST "/api/v1/uploads/$UPB/complete" "$TOKEN1" '{}'
http_is "complete (sha matches)" 200
jtrue "…ok true" "d['ok']==True"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"'"$PKGB"'","date":"2026-12-07","size":10,"sha256":"'"$SHA10"'"}'
jtrue "re-asking a completed package says status complete" "d['status']=='complete'"
devput "/api/v1/uploads/$UPB?offset=10" "$TOKEN1" "$TMP/four.bin"
http_is "PUT to a completed upload -> 409" 409
jtrue "…error already_complete" "d['error']=='already_complete'"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"wrongsha-'"$TS"'","date":"2026-12-07","size":10,"sha256":"'"$(printf '0%.0s' $(seq 1 64))"'"}'
UPW=$(J "d['upload_id']")
devput "/api/v1/uploads/$UPW?offset=0" "$TOKEN1" "$TMP/ten.bin"
dev POST "/api/v1/uploads/$UPW/complete" "$TOKEN1" '{}'
http_is "complete with a wrong sha256 -> 422" 422
jtrue "…error sha256_mismatch" "d['error']=='sha256_mismatch'"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"wrongsha-'"$TS"'","date":"2026-12-07","size":10,"sha256":"'"$(printf '0%.0s' $(seq 1 64))"'"}'
jtrue "…partial data was discarded (received 0, partial)" "d['received']==0 and d['status']=='partial'"
head -c 9437184 /dev/zero >"$TMP/nine.bin"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"chunk-'"$TS"'","date":"2026-12-07","size":12582912,"sha256":"'"$SHA10"'"}'
UPC=$(J "d['upload_id']")
devput "/api/v1/uploads/$UPC?offset=0" "$TOKEN1" "$TMP/nine.bin"
http_is "PUT chunk larger than max_chunk (9 MiB) -> 413" 413
jtrue "…error chunk_too_large" "d['error']=='chunk_too_large'"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"chunk-'"$TS"'","date":"2026-12-07","size":12582912,"sha256":"'"$SHA10"'"}'
jtrue "…the oversize chunk was discarded entirely (received still 0)" "d['received']==0"
dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"other-'"$TS"'","date":"2026-12-07","size":10,"sha256":"'"$SHA10"'"}'
OTHERUP=$(J "d['upload_id']")
dev PUT "/api/v1/uploads/$OTHERUP?offset=0" ""
http_is "PUT without a token -> 401" 401

sim upload --state "$SF1" --size-mb 1 --chunk-mb 1 --corrupt
eq "fde-sim upload --corrupt -> exit 21 (422 sha256_mismatch)" "$SRC" 21
jtrue "…server discarded the data: received_after 0, partial" "d['error']=='sha256_mismatch' and d['received_after']==0 and d['status_after']=='partial'" "$SOUT"
simx "fde-sim upload with 0.25 MB chunks, interrupted at 0.5 MB, 2 MB" 0 upload --state "$SF1" --size-mb 2 --chunk-mb 0.25 --interrupt-after-mb 0.5
jtrue "…interrupted and finished" "d['interrupted'] and d['final_status']=='complete' and d['puts']>=8" "$SOUT"
simx "fde-sim re-upload of an identical complete package returns complete at once" 0 upload --state "$SF1" --size-mb 1 --package-id "dup-$TS" --date "$DATE1"

# admin API guards
cp "$PJ" "$TMP/pj-copy.jar"
HTTP=$(curl -sk --max-time 30 -o "$TMP/body" -w '%{http_code}' -b "$TMP/pj-copy.jar" -X POST -H 'Content-Type: application/json' --data "$(jobj user_name "csrf-$TS")" "$BASE/api/admin/companies/$A_ID/keys"); BODY=$(cat "$TMP/body")
http_is "non-GET admin call without X-FDE-Admin -> 403" 403
jtrue "…error csrf" "d['error']=='csrf'"
PG "/api/admin/companies/$A_ID/keys"
jtrue "…and no key was created" "not any(k['user_name']=='csrf-$TS' for k in d)"
HTTP=$(curl -sk --max-time 30 -o "$TMP/body" -w '%{http_code}' -b "$TMP/pj-copy.jar" -X DELETE -H 'Content-Type: application/json' "$BASE/api/admin/keys/$K4_ID"); BODY=$(cat "$TMP/body")
case $HTTP in 403|404|405) pass "DELETE without header is not accepted ($HTTP)" ;; *) fail "DELETE without header is not accepted" "HTTP $HTTP" ;; esac

# =============================================================================================
section "company disable (company C)"
# =============================================================================================
mk_key "$C_ID" "C用戶-$TS" "IT" || die "key for C" "x"
KC1_CODE=$KCODE
SFC=$TMP/devC.json
simx "enroll a device in company C" 0 enroll --code "$KC1_CODE" --machine "e2e-mc-$TS" --state "$SFC"
simx "heartbeat" 0 heartbeat --state "$SFC"
mk_key "$C_ID" "C用戶2-$TS" "IT" || die "key for C" "x"
KC2_CODE=$KCODE
req "$CJ" GET /api/admin/me
http_is "company C admin session works" 200
PPATCH "/api/admin/companies/$C_ID" '{"active":false}'
http_is "disable company C" 200
simx "heartbeat of a C device -> 401 (exit 14)" 14 heartbeat --state "$SFC"
sim_err_is "…error company_disabled" company_disabled
simx "enroll with a C key -> 403 company_disabled (exit 16)" 16 enroll --code "$KC2_CODE" --machine "e2e-mc2-$TS" --state "$TMP/xc.json"
sim_err_is "…error company_disabled" company_disabled
req "$TMP/cj2.jar" POST /api/admin/login "$(jobj username "$C_ADMIN_USER" password "$C_PW")"
case $HTTP in 401|403) pass "C admin cannot log in while disabled ($HTTP)" ;; *) fail "C admin cannot log in while disabled" "HTTP $HTTP ${BODY:0:160}" ;; esac
req "$CJ" GET /api/admin/overview
case $HTTP in 401|403) pass "C admin's existing session stops working ($HTTP)" ;; *) fail "C admin's existing session stops working" "HTTP $HTTP ${BODY:0:160}" ;; esac
dev_get "$(stget "$SFC" "d['device_id']")"
jtrue "device of a disabled company is off / company_disabled" "d['state']=='off' and d['off_reason']=='company_disabled'"
PPATCH "/api/admin/companies/$C_ID" '{"active":true}'
http_is "enable company C" 200
simx "heartbeat works again" 0 heartbeat --state "$SFC"
simx "enroll with a C key works again" 0 enroll --code "$KC2_CODE" --machine "e2e-mc2-$TS" --state "$TMP/xc.json"
req "$TMP/cj3.jar" POST /api/admin/login "$(jobj username "$C_ADMIN_USER" password "$C_PW")"
http_is "C admin can log in again" 200

# =============================================================================================
section "7a. company B fixtures (platform view)"
# =============================================================================================
mk_key "$B_ID" "e2e-userB-$TS" "營業" || die "key for B" "x"
KB_ID=$KID; KB_CODE=$KCODE
SFB=$TMP/devB.json; OUTB=$TMP/pkgB.bin
simx "B: fde-sim run (2 MB, cut at 1 MB)" 0 run --code "$KB_CODE" --machine "e2e-mb-$TS" --state "$SFB" --size-mb 2 --chunk-mb 1 --interrupt-after-mb 1 --out "$OUTB" --os-family macos
DEVB=$(J "d['device_id']" "$SOUT"); DATEB=$(J "d['date']" "$SOUT")
jtrue "B: device label is JP-NN and company utc offset is 540" "__import__('re').fullmatch(r'JP-[0-9]{2}', d['device_label']) and d['utc_offset_min']==540" "$(cat "$SFB")"
mk_key "$B_ID" "e2e-userB2-$TS" "營業" || die "second key for B" "x"
KB2_ID=$KID
simx "B: heartbeat perm-off (keeps an open perm alert in B)" 0 heartbeat --state "$SFB" --profile perm-off --event perm_changed
bperm() { has_alert "$DEVB" perm open; }
if wait_for 40 bperm; then pass "B: open perm alert exists"; else fail "B: open perm alert exists" "none"; fi
PG "/api/admin/alerts?status=open"
BALERT=$(J "next((a['id'] for a in d if a['device_id']==$DEVB and a['rule']=='perm'), '')")
PP "/api/admin/devices/$DEVB/commands" '{"kind":"recheck"}'
CMDB=$(J "d['id']")
PP /api/admin/settings/save "{\"layers\":{\"company:$B_ID\":{\"keepDays\":14},\"device:$DEVB\":{\"shotQ\":45}}}"
http_is "B: platform sets a company layer and a device layer" 200
PG "/api/admin/devices/$DEVB/packages?date=$DATEB"
BUP=$(J "d[0]['upload_id']")
PG "/api/admin/devices/$DEVB/download?date=$DATEB"
http_is "B: platform can download B's day bundle" 200
PG /api/admin/uploads?range=24h
jtrue "uploads (platform): by_company holds both A and B, disk has total/free" "any('$A_ID' in b['by_company'] for b in d['buckets']) and any('$B_ID' in b['by_company'] for b in d['buckets']) and d['disk']['total_bytes'] and d['disk']['free_bytes'] is not None"
PG /api/admin/uploads?range=14d
jtrue "uploads 14d: 14 buckets, oldest first" "d['range']=='14d' and len(d['buckets'])==14 and d['buckets'][0]['start']<d['buckets'][-1]['start']"
echo "B fixtures: company=$B_ID device=$DEVB key=$KB_ID key2=$KB2_ID upload=$BUP alert=$BALERT command=$CMDB"
[ -n "$BUP" ] && [ -n "$BALERT" ] || die "B fixtures" "missing upload id or alert id"

# =============================================================================================
section "7b. company isolation: company A admin must not see or touch company B"
# =============================================================================================
LEAK="E2E-B-$TS|e2e-userB-$TS|e2e-userB2-$TS|E2E-MB-$TS|e2e-mb-$TS|e2e${B_ADMIN_USER#e2e}"
noleak() { # noleak NAME  (uses $BODY)
  if printf '%s' "$BODY" | grep -Eq "$LEAK"; then
    fail "$1" "response contains company B data: $(printf '%s' "$BODY" | grep -Eo "$LEAK" | head -1)"
  else
    pass "$1"
  fi
}
AG /api/admin/overview
http_is "A admin: GET overview" 200
noleak "overview: no B names"
jtrue "overview: only company A, only A devices (and at least one)" "[c['id'] for c in d['companies']]==[$A_ID] and len(d['devices'])>=1 and all(x['company_id']==$A_ID for x in d['devices']) and all(x['id']!=$DEVB for x in d['devices'])"
AG "/api/admin/alerts?status=open"
http_is "A admin: GET alerts (open)" 200
noleak "alerts open: no B names"
jtrue "alerts open: all company A, not the B alert" "all(a['company_id']==$A_ID and a['device_id']!=$DEVB and a['id']!=$BALERT for a in d)"
AG "/api/admin/alerts?status=closed"
noleak "alerts closed: no B names"
jtrue "alerts closed: all company A" "all(a['company_id']==$A_ID for a in d)"
AG /api/admin/events?limit=500
http_is "A admin: GET events" 200
noleak "events: no B names"
jtrue "events: only company A events (no platform-only, no B)" "len(d)>=1 and all(e['company_id']==$A_ID and e['device_id']!=$DEVB for e in d)"
AG "/api/admin/events?device_id=$DEVB"
if [ "$HTTP" = 403 ] || [ "$HTTP" = 404 ] || { [ "$HTTP" = 200 ] && jt "d==[]"; }; then pass "events?device_id=<B device>: refused or empty ($HTTP)"; else fail "events?device_id=<B device>" "HTTP $HTTP ${BODY:0:160}"; fi
AG /api/admin/events?type=key
noleak "events?type=key: no B names"
AG /api/admin/events?type=setting
noleak "events?type=setting: no B names"
AG /api/admin/uploads?range=24h
http_is "A admin: GET uploads 24h" 200
noleak "uploads 24h: no B names"
jtrue "uploads 24h: by_company only A; devices only A; no server-wide disk numbers" "all(set(b['by_company'].keys()) <= {'$A_ID'} for b in d['buckets']) and all(x['company_id']==$A_ID for x in d['devices']) and d['disk'].get('total_bytes') is None and d['disk'].get('free_bytes') is None"
AG /api/admin/uploads?range=14d
jtrue "uploads 14d: by_company only A" "all(set(b['by_company'].keys()) <= {'$A_ID'} for b in d['buckets']) and all(x['company_id']==$A_ID for x in d['devices'])"
AG /api/admin/settings
http_is "A admin: GET settings" 200
noleak "settings: no B names"
jtrue "settings: editable_all false; layers only all/company:A/device:<A>; companies only A; devices only A" "d['editable_all']==False and 'company:$B_ID' not in d['layers'] and 'device:$DEVB' not in d['layers'] and [c['id'] for c in d['companies']]==[$A_ID] and all(x['company_id']==$A_ID for x in d['devices']) and all(k=='all' or k=='company:$A_ID' or k.startswith('device:') for k in d['layers'])"
jtrue "settings: no layer or version of B (versions only for visible scopes)" "'company:$B_ID' not in d['versions'] and 'device:$DEVB' not in d['versions']"
AG /api/admin/companies
http_is "A admin: GET companies" 200
noleak "companies: no B names"
jtrue "companies: exactly [A]" "[c['id'] for c in d]==[$A_ID]"
AG "/api/admin/companies/$A_ID/keys"
http_is "A admin: GET own keys" 200
noleak "own keys: no B names"
jtrue "own keys: all company A, at least one" "len(d)>=1 and all(k['company_id']==$A_ID for k in d)"
AG /api/admin/alert-rules
http_is "A admin: GET alert-rules (default scope)" 200
jtrue "alert-rules: default scope is company:A" "d['scope']=='company:$A_ID'"
AG "/api/admin/alert-rules?scope=all"
jtrue "alert-rules scope=all is readable but not editable" "d['editable']==False"
AG "/api/admin/alerts?status=open"
A_OPEN=$(J 'len(d)')
AG /api/admin/badge
jtrue "badge equals the number of open alerts the A admin can list ($A_OPEN)" "d['open_alerts']==$A_OPEN"
AG /api/admin/me
jtrue "/me open_alerts is scoped to A as well" "d['open_alerts']==$A_OPEN"
AG /api/admin/server
http_is "A admin: GET server info is allowed" 200
noleak "server info: no B names"
jtrue "server info: disk is null for a company admin" "d.get('disk') is None"

ADEV=$DEV1
AG "/api/admin/devices/$ADEV"
http_is "A admin: own device detail works (positive control)" 200
AG "/api/admin/devices/$ADEV/package-dates"
http_is "A admin: own package-dates works (positive control)" 200
curl -sk -o "$TMP/own.bin" -w '%{http_code}' -b "$AJ" "$BASE/api/admin/devices/$ADEV/packages/$UP1/download" >"$TMP/code"
eq "A admin: downloads its own package (positive control)" "$(cat "$TMP/code")" 200
cmp -s "$TMP/own.bin" "$OUT1" && pass "…byte-identical" || fail "…byte-identical" "differs"

echo "-- B-specific endpoints as company A admin (expect 403/404, never data)"
denied "GET device detail of B" "$AJ" GET "/api/admin/devices/$DEVB"
denied "GET package-dates of B device" "$AJ" GET "/api/admin/devices/$DEVB/package-dates"
denied "GET packages of B device" "$AJ" GET "/api/admin/devices/$DEVB/packages?date=$DATEB"
denied "download B package (via B device path)" "$AJ" GET "/api/admin/devices/$DEVB/packages/$BUP/download"
denied "download B package (via A device path)" "$AJ" GET "/api/admin/devices/$ADEV/packages/$BUP/download"
denied "download A package (via B device path)" "$AJ" GET "/api/admin/devices/$DEVB/packages/$UP1/download"
denied "download B day bundle" "$AJ" GET "/api/admin/devices/$DEVB/download?date=$DATEB"
denied "command to B device" "$AJ" POST "/api/admin/devices/$DEVB/commands" '{"kind":"recheck"}'
denied "GET keys of company B" "$AJ" GET "/api/admin/companies/$B_ID/keys"
denied "create key in company B" "$AJ" POST "/api/admin/companies/$B_ID/keys" '{"user_name":"intruder"}'
denied "revoke B key" "$AJ" POST "/api/admin/keys/$KB_ID/revoke"
denied "enable B key" "$AJ" POST "/api/admin/keys/$KB_ID/enable"
denied "unbind B key" "$AJ" POST "/api/admin/keys/$KB_ID/unbind"
denied "regenerate B key" "$AJ" POST "/api/admin/keys/$KB2_ID/regenerate"
denied "PATCH B key" "$AJ" PATCH "/api/admin/keys/$KB_ID" '{"user_name":"hacked"}'
denied "settings save company:B" "$AJ" POST /api/admin/settings/save "{\"layers\":{\"company:$B_ID\":{\"keepDays\":0}}}"
denied "settings save device:B" "$AJ" POST /api/admin/settings/save "{\"layers\":{\"device:$DEVB\":{\"shotQ\":95}}}"
denied "settings save all" "$AJ" POST /api/admin/settings/save '{"layers":{"all":{"keepDays":0}}}'
denied "settings save own + B in one request" "$AJ" POST /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{\"keepDays\":0},\"company:$B_ID\":{\"keepDays\":0}}}"
denied "GET alert-rules of company B" "$AJ" GET "/api/admin/alert-rules?scope=company:$B_ID"
denied "PUT alert-rules of company B" "$AJ" PUT "/api/admin/alert-rules?scope=company:$B_ID" '{"rules":{"perm":{"on":false,"threshold":null}}}'
denied "PUT alert-rules scope=all" "$AJ" PUT "/api/admin/alert-rules?scope=all" '{"rules":{"perm":{"on":false,"threshold":null}}}'
denied "close B alert" "$AJ" POST "/api/admin/alerts/$BALERT/close"
denied "PATCH company B" "$AJ" PATCH "/api/admin/companies/$B_ID" '{"name":"hijacked","active":false}'
denied "PATCH own company (platform-only)" "$AJ" PATCH "/api/admin/companies/$A_ID" '{"name":"renamed"}'
denied "create a company (platform-only)" "$AJ" POST /api/admin/companies '{"name":"x","region":"TW","admin_username":"x","admin_display_name":"x"}'
denied "add an admin to company B" "$AJ" POST "/api/admin/companies/$B_ID/admins" '{"username":"intruder","display_name":"x"}'
denied "add an admin to own company (platform-only)" "$AJ" POST "/api/admin/companies/$A_ID/admins" '{"username":"intruder2","display_name":"x"}'
denied "reset B admin password" "$AJ" POST "/api/admin/admins/$B_ADMIN_ID/reset"
denied "reset own admin (platform-only)" "$AJ" POST "/api/admin/admins/$A_ADMIN_ID/reset"
sim command-result --state "$SF1" --id "$CMDB" --ok true
eq "device API: A device cannot report a result for B's command (404)" "$(J "d['status']" "$SOUT")" "404"

echo "-- positive controls: company A admin can work inside its own company"
mk_key_a() { # as the A admin
  AP "/api/admin/companies/$A_ID/keys" "$(jobj user_name "A-self-$TS" dept "x")"
}
mk_key_a
http_is "A admin creates a key in its own company" 200
AKEY=$(J "d['key']['id']")
AP "/api/admin/keys/$AKEY/revoke"
http_is "A admin revokes its own key" 200
AP "/api/admin/keys/$AKEY/enable"
http_is "A admin enables its own key" 200
AP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{\"shotWidth\":1920}}}"
http_is "A admin saves its company settings" 200
simx "A device receives the company admin's change" 0 heartbeat --state "$SF1"
jtrue "…config.shotWidth==1920" "d['body']['config']['shotWidth']==1920" "$SOUT"
AP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{}}}"
http_is "A admin clears its company settings" 200
req "$AJ" PUT "/api/admin/alert-rules?scope=company:$A_ID" '{"rules":{"noboot":{"on":false,"threshold":null}}}'
http_is "A admin saves alert rules for its company" 200

echo "-- nothing of B changed"
PG "/api/admin/companies/$B_ID/keys"
jtrue "B keys: KB still bound to the same device, KB2 still unused, names intact" "[k for k in d if k['id']==$KB_ID][0]['status']=='bound' and [k for k in d if k['id']==$KB_ID][0]['user_name']=='e2e-userB-$TS' and [k for k in d if k['id']==$KB2_ID][0]['status']=='unused' and [k for k in d if k['id']==$KB2_ID][0]['user_name']=='e2e-userB2-$TS'"
PG /api/admin/companies
jtrue "B company: name intact, still active" "[c for c in d if c['id']==$B_ID][0]['name']=='$B_NAME' and [c for c in d if c['id']==$B_ID][0]['active']==True and [c for c in d if c['id']==$A_ID][0]['name']=='$A_NAME'"
PG /api/admin/settings
jtrue "B settings: keepDays 14 and shotQ 45 untouched; platform defaults untouched" "d['layers']['company:$B_ID']=={'keepDays':14} and d['layers']['device:$DEVB']=={'shotQ':45} and d['layers']['all']['keepDays']==$ALL_KEEP"
PG "/api/admin/alerts?status=open"
jtrue "B alert still open" "any(a['id']==$BALERT for a in d)"
PG "/api/admin/alert-rules?scope=company:$B_ID"
jtrue "B alert rules untouched (perm still on)" "{r['key']:r for r in d['rules']}['perm']['on']==True"
dev_get "$DEVB"
jtrue "B device intact (not revoked, one command pending)" "d['key']['status']=='bound' and sum(1 for c in d['commands'] if c['id']==$CMDB and c['result_at'] is None)==1"

# =============================================================================================
section "8. upload retention + server disk alert (v0.0.6)"
# =============================================================================================
req "$PJ" GET /api/admin/me
OFF=$(J "d['server']['display_utc_offset_min']")
case $OFF in ''|*[!0-9-]*) OFF=480 ;; esac
# day_ago N -> platform-local date N days before today (YYYY-MM-DD)
day_ago() {
  python3 -I -c '
import sys, time, datetime
off = int(sys.argv[2])
d = datetime.datetime.fromtimestamp(time.time() + off * 60, datetime.timezone.utc).date() - datetime.timedelta(days=int(sys.argv[1]))
print(d.isoformat())
' "$1" "$OFF"
}
PG /api/admin/server
http_is "server info (platform)" 200
jtrue "retention: options 30/90/180/365/0, default 180, cleanup at 03:00, next run within a day" "d['retention']['options']==[30,90,180,365,0] and d['retention']['default_days']==180 and d['retention']['days'] in (30,90,180,365,0) and d['retention']['cleanup_time']=='03:00' and 0 < d['retention']['next_run_at'] - d['now_hint'] <= 86400" "$(python3 -I -c 'import json,sys,time; d=json.loads(sys.argv[1]); d["now_hint"]=int(time.time()); print(json.dumps(d))' "$BODY")"
jtrue "retention: keep_from = today - days; impact listed for every option" "(d['retention']['keep_from'] is None)==(d['retention']['days']==0) and [x['days'] for x in d['retention']['impact']]==[30,90,180,365,0] and all(('packages' in x and 'bytes' in x) for x in d['retention']['impact'])"
RET0=$(J "d['retention']['days']")
HOOKS=$(J "d['test_hooks']")
jtrue "disk: alert line = max(20 GiB, 10 % of the disk), low = free below the line" "d['disk']['alert_threshold_bytes']==max(20*1024**3, d['disk']['total_bytes']//10) and d['disk']['low']==(d['disk']['free_bytes']<d['disk']['alert_threshold_bytes'])"
DISK_LOW=$(J "d['disk']['low']")
echo "   (disk: total $(J "d['disk']['total_bytes']") free $(J "d['disk']['free_bytes']") low=$DISK_LOW, retention $RET0 days, test hooks $HOOKS)"
if [ "$HOOKS" = true ]; then
  PP /api/admin/test/disk '{}'
  http_is "test hook: reset the disk numbers to the real ones" 200
  PG /api/admin/server
fi
jtrue "disk: an open server alert exists exactly when the disk is low" "(d['disk']['alert'] is not None)==d['disk']['low']"

echo "-- only platform admins see / change it"
AG /api/admin/server
jtrue "company admin: server info has no retention, no disk, no test hooks" "d.get('retention') is None and d.get('disk') is None and d.get('test_hooks')==False"
denied "company admin cannot change retention" "$AJ" PUT /api/admin/server/retention '{"days":30}'
denied "company admin cannot use the test cleanup hook" "$AJ" POST /api/admin/test/cleanup
denied "company admin cannot use the test disk hook" "$AJ" POST /api/admin/test/disk '{"free_bytes":1}'
PPUT /api/admin/server/retention '{"days":7}'
http_is "retention 7 days (not an option) -> 400" 400
PPUT /api/admin/server/retention '{"days":"forever"}'
http_is "retention with a non-number -> 400/422" 400 422
NEWRET=90; [ "$RET0" = 90 ] && NEWRET=30
PPUT /api/admin/server/retention "{\"days\":$NEWRET}"
http_is "platform sets retention to $NEWRET days" 200
KEEP=$(day_ago "$NEWRET")
jtrue "…days $NEWRET, keep_from $KEEP" "d['days']==$NEWRET and d['keep_from']=='$KEEP'"
PG "/api/admin/events?type=setting&limit=50"
jtrue "a setting event records the change (platform-only, with actor)" "any(e['title']=='上傳資料保留天數' and '$NEWRET 天' in e['text'] and e['company_id'] is None and e['actor'] for e in d)"
AG /api/admin/events?limit=500
jtrue "company admin does not see the retention event" "not any(e['title'] in ('上傳資料保留天數','過期資料清理') for e in d)"

echo "-- a day past the retention period: 410 expired instead of an error"
D_GONE=$(day_ago $((NEWRET + 40)))
PG "/api/admin/devices/$DEV1/packages?date=$D_GONE"
http_is "packages of a day past retention -> 410" 410
jtrue "…error expired, message 已超過保留期，已刪除" "d['error']=='expired' and d['message']=='已超過保留期，已刪除'"
req "$PJ" GET "/api/admin/devices/$DEV1/download?date=$D_GONE"
http_is "day download past retention -> 410" 410
jtrue "…error expired, message 已超過保留期，已刪除" "d['error']=='expired' and d['message']=='已超過保留期，已刪除'"
AG "/api/admin/devices/$DEV1/download?date=$D_GONE"
http_is "company admin: same 410 for its own device" 410
jtrue "…error expired" "d['error']=='expired'"
D_EMPTY=$(day_ago 3)
PG "/api/admin/devices/$DEV1/packages?date=$D_EMPTY"
jtrue "a day inside retention without data -> 200 [] (not expired)" "d==[]"
req "$PJ" GET "/api/admin/devices/$DEV1/download?date=$D_EMPTY"
http_is "day download inside retention without data -> 404" 404

if [ "$HOOKS" = true ]; then
  echo "-- cleanup (run now through the test hook)"
  D_OLD=$(day_ago $((NEWRET + 1))); D_EDGE=$KEEP; D_IN=$(day_ago $((NEWRET - 1)))
  ret_up() { # ret_up TAG DATE -> RUP (upload id)
    RUP=
    if simx "upload a package dated $2 ($1)" 0 upload --state "$SF1" --size-mb 0.1 --chunk-mb 1 --package-id "ret-$1-$TS" --date "$2"; then
      RUP=$(J "d['upload_id']" "$SOUT")
    fi
  }
  ret_up old "$D_OLD"; RUP_OLD=$RUP
  ret_up edge "$D_EDGE"; RUP_EDGE=$RUP
  ret_up in "$D_IN"; RUP_IN=$RUP
  PG "/api/admin/devices/$DEV1/packages?date=$D_OLD"
  jtrue "a package already past retention is still accepted (device API unchanged) and listed until the cleanup" "any(x['upload_id']=='$RUP_OLD' for x in d)"
  PP /api/admin/test/cleanup
  http_is "run the daily cleanup now" 200
  jtrue "…deleted >= 1 package, keep_from $D_EDGE, nothing failed" "d['packages']>=1 and d['bytes']>=104858 and d['keep_from']=='$D_EDGE' and d['failed']==0 and d['days']==$NEWRET"
  PG "/api/admin/devices/$DEV1/packages?date=$D_OLD"
  http_is "deleted day: packages -> 410 expired" 410
  curl -sk --max-time 60 -b "$PJ" -o "$TMP/gone.bin" -w '%{http_code}' "$BASE/api/admin/devices/$DEV1/download?date=$D_OLD" >"$TMP/code"
  eq "deleted day: day download -> 410" "$(cat "$TMP/code")" 410
  jtrue "…says 已超過保留期，已刪除" "d['message']=='已超過保留期，已刪除'" "$(cat "$TMP/gone.bin")"
  req "$PJ" GET "/api/admin/devices/$DEV1/packages/$RUP_OLD/download"
  http_is "deleted package: single download -> 404" 404
  PG "/api/admin/devices/$DEV1/packages?date=$D_EDGE"
  jtrue "package dated exactly keep_from ($D_EDGE) is kept" "any(x['upload_id']=='$RUP_EDGE' for x in d)"
  PG "/api/admin/devices/$DEV1/packages?date=$D_IN"
  jtrue "package inside retention ($D_IN) is kept" "any(x['upload_id']=='$RUP_IN' for x in d)"
  code=$(curl -sk --max-time 60 -b "$PJ" -o "$TMP/edge.zip" -w '%{http_code}' "$BASE/api/admin/devices/$DEV1/download?date=$D_EDGE")
  eq "kept day still downloads (200)" "$code" 200
  PG "/api/admin/devices/$DEV1/package-dates"
  jtrue "package-dates: deleted day gone, kept day listed" "not any(x['date']=='$D_OLD' for x in d) and any(x['date']=='$D_EDGE' for x in d)"
  PG "/api/admin/events?type=upload&limit=50"
  jtrue "one 過期資料清理 event: count, size, cut-off date and earliest remaining date (platform-only)" "any(e['title']=='過期資料清理' and ' 包、' in e['text'] and (' GB' in e['text'] or ' MB' in e['text']) and '$D_EDGE' in e['text'] and '最早' in e['text'] and e['company_id'] is None and e['device_id'] is None for e in d)"
  AG /api/admin/events?limit=500
  jtrue "company admin does not see the cleanup event" "not any(e['title']=='過期資料清理' for e in d)"
  PG /api/admin/server
  jtrue "server info: last_run shows the cleanup" "d['retention']['last_run']['packages']>=1 and d['retention']['last_run']['keep_from']=='$D_EDGE'"
  PPUT /api/admin/server/retention '{"days":0}'
  http_is "retention 永久 (0)" 200
  jtrue "…keep_from null" "d['days']==0 and d['keep_from'] is None"
  ret_up ancient 2001-01-01; RUP_ANC=$RUP
  PP /api/admin/test/cleanup
  jtrue "永久: the cleanup deletes nothing" "d['packages']==0 and d['keep_from'] is None"
  PG "/api/admin/devices/$DEV1/packages?date=2001-01-01"
  jtrue "…the 2001-01-01 package is still there" "any(x['upload_id']=='$RUP_ANC' for x in d)"
  PPUT /api/admin/server/retention "{\"days\":$NEWRET}"
  PP /api/admin/test/cleanup
  jtrue "back to $NEWRET days: the next cleanup deletes the 2001 package" "d['packages']>=1"
  PG "/api/admin/devices/$DEV1/packages?date=2001-01-01"
  http_is "…2001-01-01 is now 410 expired" 410

  echo "-- disk alert (fake disk numbers through the test hook)"
  G=1073741824
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((50 * G))}"
  http_is "fake disk: 1000 GB, 50 GB free" 200
  jtrue "…line 100 GB (10 %), low, alert open" "d['alert_threshold_bytes']==100*1024**3 and d['low']==True and d['alert'] is not None"
  PG "/api/admin/alerts?status=open"
  DISK_ALERT=$(J "next((a['id'] for a in d if a['rule']=='disk'), '')")
  jtrue "platform sees one server alert: rule disk, scope server, no device/company, crit, 硬碟" "sum(1 for a in d if a['rule']=='disk')==1 and all(a['scope']=='server' and a['device_id'] is None and a['company_id'] is None and a['severity']=='crit' and '硬碟' in a['title'] and '50 GB' in a['body'] and '100 GB' in a['body'] for a in d if a['rule']=='disk')"
  P_OPEN=$(J 'len(d)')
  PG /api/admin/badge
  jtrue "platform badge counts it ($P_OPEN)" "d['open_alerts']==$P_OPEN"
  PG /api/admin/server
  jtrue "server info shows the open alert" "d['disk']['low']==True and d['disk']['alert']['id']==${DISK_ALERT:-0}"
  AG "/api/admin/alerts?status=open"
  jtrue "company admin does not see the server alert" "not any(a['rule']=='disk' or a.get('scope')=='server' for a in d)"
  A_OPEN2=$(J 'len(d)')
  AG /api/admin/badge
  jtrue "company admin badge does not count it" "d['open_alerts']==$A_OPEN2"
  denied "company admin cannot close the server alert" "$AJ" POST "/api/admin/alerts/$DISK_ALERT/close"
  PG "/api/admin/events?type=alert&limit=50"
  jtrue "alert event for the disk (platform-only)" "any(e['text']=='伺服器硬碟空間不足' and e['company_id'] is None and e['device_id'] is None for e in d)"
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((G / 2))}"
  jtrue "fake disk: 0.5 GB free" "d['free_bytes']==$((G / 2)) and d['low']==True"
  TOKEN1=$(stget "$SF1" "d['token']")
  dev POST /api/v1/uploads "$TOKEN1" '{"package_id":"nospace-'"$TS"'","date":"'"$D_IN"'","size":10,"sha256":"'"$SHA10"'"}'
  http_is "upload with no space left -> 507 (unchanged)" 507
  jtrue "…error insufficient_storage" "d['error']=='insufficient_storage'"
  PG "/api/admin/alerts?status=open"
  jtrue "still exactly one disk alert (updated, not duplicated)" "sum(1 for a in d if a['rule']=='disk')==1 and any(a['rule']=='disk' and '512 MB' in a['body'] for a in d)"
  PP "/api/admin/alerts/$DISK_ALERT/close"
  http_is "platform marks the disk alert handled" 200
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((40 * G))}"
  jtrue "while the disk stays low after 標為已處理, no new alert" "d['low']==True and d['alert'] is None"
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((500 * G))}"
  jtrue "space back (500 GB free): not low, no alert" "d['low']==False and d['alert'] is None"
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((60 * G))}"
  DISK_ALERT2=$(J "(d['alert'] or {}).get('id', '')")
  jtrue "low again after recovering: a new alert opens" "d['low']==True and d['alert'] is not None and d['alert']['id']!=${DISK_ALERT:-0}"
  PP /api/admin/test/disk "{\"total_bytes\":$((1000 * G)),\"free_bytes\":$((101 * G))}"
  jtrue "free just above the line (101 GB): alert closes by itself" "d['low']==False and d['alert'] is None"
  PG "/api/admin/alerts?status=closed"
  jtrue "…closed_reason 空間已恢復" "any(a['id']==${DISK_ALERT2:-0} and '空間已恢復' in (a['closed_reason'] or '') and a['scope']=='server' for a in d)"
  AG "/api/admin/alerts?status=closed"
  jtrue "company admin does not see closed server alerts either" "not any(a.get('scope')=='server' or a['rule']=='disk' for a in d)"
  PP /api/admin/test/disk '{}'
  http_is "reset the fake disk numbers" 200
  jtrue "…real numbers again; alert open exactly when really low" "(d['alert'] is not None)==d['low']"
else
  skip "retention cleanup + disk alert open/close (server not started with FDE_TEST_HOOKS=1; see tests/README.md)"
fi
PPUT /api/admin/server/retention "{\"days\":$RET0}"
http_is "restore retention to $RET0 days" 200

# =============================================================================================
section "9. file backup (v0.0.7): settings keys, heartbeat fields, the sixth light"
# =============================================================================================
FT_DEF='["doc","docx","docm","dot","dotx","rtf","odt","xls","xlsx","xlsm","xlsb","csv","ods","ppt","pptx","pptm","odp"]'
PG /api/admin/settings
http_is "GET /settings" 200
jtrue "settings: layers.all has the four file keys with their defaults" "d['layers']['all']['files']==False and d['layers']['all']['fileTypes']==$FT_DEF and d['layers']['all']['fileBigMB']==500 and d['layers']['all']['fileBigGap']==30"
jtrue "settings: company A layer has no file keys yet" "not any(k.startswith('file') for k in d['layers'].get('company:$A_ID', {}))"

mk_key "$A_ID" "文件測試-$TS" "設計" || die "key for the file light test" "x"
SFF=$TMP/devfile.json
simx "enroll a device for the file light" 0 enroll --code "$KCODE" --machine "e2e-file-$TS" --state "$SFF"
DEVF=$(stget "$SFF" "d['device_id']")
TOKENF=$(stget "$SFF" "d['token']")
jtrue "enroll config carries the file keys (defaults)" "d['config']['files']==False and d['config']['fileTypes']==$FT_DEF and d['config']['fileBigMB']==500 and d['config']['fileBigGap']==30" "$(cat "$SFF")"
# alternate active/idle so consecutive heartbeats are not held back by the 10 s per-device limit
FK=idle
fhb() { # fhb [fde-sim heartbeat args]
  if [ "$FK" = active ]; then FK=idle; else FK=active; fi
  sim heartbeat --state "$SFF" --kind "$FK" "$@"
  [ "$SRC" = 0 ] || fail "heartbeat $*" "exit $SRC: ${SOUT:0:200} ${SERR:0:200}"
}
file_light_is() { # file_light_is NAME STATUS REASON_PART [EXTRA_PYTHON_CONDITION]
  dev_get "$DEVF"
  jtrue "$1" "d['lights']['file']['status']=='$2' and '$3' in d['lights']['file']['reason']${4:+ and ($4)}"
}

fhb
file_light_is "file light: setting off -> idle 已在設定中關閉 (six lights in total)" idle "已在設定中關閉" "len(d['lights'])==6 and d['needs_attention']==False"
fhb --file-state running
file_light_is "file light: setting off -> idle even if the client says running" idle "已在設定中關閉"
jtrue "heartbeat: file_state, last_ok.file, count_1h.file_saves / file_versions are stored as received" "d['last_heartbeat_raw']['file_state']=='running' and d['last_heartbeat_raw']['count_1h']['file_versions']==3 and d['last_heartbeat_raw']['count_1h']['file_saves']==5 and d['last_heartbeat_raw']['last_ok']['file']"
PG /api/admin/overview
jtrue "overview: the device summary has the file light too" "[x for x in d['devices'] if x['id']==$DEVF][0]['lights']['file']['status']=='idle'"

echo "-- validation (each bad value -> 400, nothing saved)"
for bad in '{"files":"yes"}' '{"files":1}' '{"files":null}' '{"fileTypes":"docx"}' '{"fileTypes":["DOCX"]}' '{"fileTypes":[".docx"]}' \
  '{"fileTypes":[" docx"]}' '{"fileTypes":["docx","docx"]}' '{"fileTypes":[""]}' '{"fileTypes":["abcdefghijk"]}' '{"fileTypes":["tar.gz"]}' \
  '{"fileTypes":[1]}' '{"fileBigMB":300}' '{"fileBigMB":"500"}' '{"fileBigMB":0}' '{"fileBigGap":15}' '{"fileBigGap":0}' '{"fileTypez":["pdf"]}'; do
  PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":$bad}}"
  http_is "file settings validation rejects $bad -> 400" 400
done
FT101=$(python3 -I -c 'import json; print(json.dumps(["x%d" % i for i in range(101)]))')
FT100=$(python3 -I -c 'import json; print(json.dumps(["x%d" % i for i in range(100)]))')
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{\"fileTypes\":$FT101}}}"
http_is "fileTypes with 101 items -> 400" 400
PP /api/admin/settings/save "{\"layers\":{\"all\":{\"fileBigGap\":45}}}"
http_is "all layer: fileBigGap 45 -> 400" 400
PG /api/admin/settings
jtrue "…nothing was saved (device layer empty, all layer unchanged)" "d['layers']['device:$DEVF']=={} and d['layers']['all']['fileBigGap']==30"
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{\"fileTypes\":$FT100}}}"
http_is "fileTypes with 100 items is accepted" 200
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{\"fileTypes\":[]}}}"
http_is "an empty fileTypes list is accepted" 200
jtrue "…and stored as []" "d['layers']['device:$DEVF']=={'fileTypes':[]}"
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{}}}"
http_is "clear the device layer" 200

echo "-- layering: company A admin turns file backup on, platform overrides one device"
AP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{\"files\":true,\"fileTypes\":[\"psd\",\"psb\",\"pdf\",\"hwp\"],\"fileBigMB\":1000,\"fileBigGap\":30}}}"
http_is "company A admin saves the file keys for company A" 200
jtrue "…fileBigGap equal to the parent (30) is dropped, the rest is kept" "d['layers']['company:$A_ID']=={'files':True,'fileTypes':['psd','psb','pdf','hwp'],'fileBigMB':1000}"
AP /api/admin/settings/save "{\"layers\":{\"all\":{\"files\":true}}}"
http_is "company A admin cannot change the platform file defaults" 403
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{\"fileBigGap\":10,\"fileBigMB\":1000,\"files\":true}}}"
http_is "platform saves a device layer for the file test device" 200
jtrue "…keys equal to the company layer are dropped (only fileBigGap stays)" "d['layers']['device:$DEVF']=={'fileBigGap':10}"
fhb
jtrue "heartbeat delivers the merged file settings (all → company → device)" "d['body']['config']['files']==True and d['body']['config']['fileTypes']==['psd','psb','pdf','hwp'] and d['body']['config']['fileBigMB']==1000 and d['body']['config']['fileBigGap']==10" "$SOUT"
dev_get "$DEVF"
jtrue "device detail: effective settings show the file keys" "d['settings']['files']==True and d['settings']['fileBigGap']==10 and d['settings']['fileTypes']==['psd','psb','pdf','hwp']"
PG "/api/admin/events?type=setting"
jtrue "setting events describe the change (文件備份 → 開啟, 備份的文件類型 → psd psb pdf hwp)" "any('文件備份 → 開啟' in e['text'] and 'psd psb pdf hwp' in e['text'] for e in d)"

echo "-- the sixth light, every branch"
file_light_is "setting on + heartbeat without file_state (old client) -> warn" warn "軟體版本太舊，不支援文件備份" "d['needs_attention']==True"
for spec in "off:warn:設定尚未套用" "paused:idle:錄製已暫停" "waiting_consent:warn:等待員工同意文件備份" "scanning:good:正在盤點文件" \
  "service_stopped:crit:文件備份服務沒有在執行" "service_missing:crit:文件備份服務未安裝" "no_permission:crit:缺少「完全磁碟取用權限」（Mac）" \
  "disk_full:crit:本機空間已滿，只記錄存檔事件" "running:good:備份 3 個版本" "standby:warn:不認得的文件備份狀態「standby」"; do
  fs=${spec%%:*}; rest=${spec#*:}; want=${rest%%:*}; text=${rest#*:}
  need=False; case $want in warn|crit) need=True ;; esac
  fhb --file-state "$fs"
  file_light_is "file_state ${fs} -> ${want} 「${text}」, needs_attention ${need}" "$want" "$text" "d['needs_attention']==$need and d['lights']['file']['count']==3 and d['lights']['file']['last_ok']"
done
PG "/api/admin/events?type=error&device_id=$DEVF"
jtrue "turning red (scanning → service_stopped) wrote an error event 文件異常" "any(e['title']=='文件異常' for e in d)"
fhb --file-state running --file-versions 7 --file-saves 12 --file-error file_copy_failed=3 --file-error file_locked
file_light_is "running with file_* errors -> warn naming each code and count" warn "「file_copy_failed」3 次" "'「file_locked」1 次' in d['lights']['file']['reason'] and d['lights']['file']['count']==7 and d['needs_attention']==True"
fhb --file-state running --file-versions 7 --file-saves 12 --file-error file_locked=0
file_light_is "running, no file errors -> good, count = file_versions" good "最近 1 小時存檔 12 次，備份 7 個版本" "d['lights']['file']['count']==7 and d['needs_attention']==False"
fhb --file-state running --profile idle
file_light_is "no keyboard/mouse activity does not change the file light" good "備份 3 個版本"
PG "/api/admin/alerts?status=open"
jtrue "the file light opens no alert (no rule for it)" "not any(a['device_id']==$DEVF for a in d)"
sim heartbeat --state "$SFF" --kind shutting_down --file-state service_stopped
file_light_is "device off -> file light idle like the others (no attention needed)" idle "已關機" "d['state']=='off' and d['needs_attention']==False and d['lights']['file']['count']==3"
dev POST /api/v1/heartbeat "$TOKENF" '{"state":"active","file_state":5}'
http_is "heartbeat with a non-string file_state -> 400" 400
dev POST /api/v1/heartbeat "$TOKENF" '{"state":"active","count_1h":{"file_versions":"many"}}'
http_is "heartbeat with a non-number count_1h.file_versions -> 400" 400
PP /api/admin/settings/save "{\"layers\":{\"device:$DEVF\":{\"files\":false}}}"
http_is "platform turns file backup off for this one device" 200
FK=idle
fhb --file-state running
jtrue "…the heartbeat config says files false for it" "d['body']['config']['files']==False" "$SOUT"
file_light_is "device-level off wins over the company layer -> idle 已在設定中關閉" idle "已在設定中關閉" "d['state']=='online'"
AG "/api/admin/devices/$DEVF"
jtrue "company A admin sees the file light of its device" "d['lights']['file']['status']=='idle'"
PP /api/admin/settings/save "{\"layers\":{\"company:$A_ID\":{},\"device:$DEVF\":{}}}"
http_is "clean up: clear company A and device layers" 200
jtrue "…all file keys back to the platform defaults" "d['layers']['company:$A_ID']=={} and d['layers']['all']['files']==False"

# =============================================================================================
if [ "$SLOW" = 1 ]; then
  section "slow: silent alert (threshold 5 min, waits up to ~7 min)"
  PPUT "/api/admin/alert-rules?scope=company:$A_ID" '{"rules":{"silent":{"on":true,"threshold":5}}}'
  http_is "set company A silent threshold to 5 min" 200
  jtrue "…rule shows threshold 5, source company" "{r['key']:r for r in d['rules']}['silent']['threshold']==5 and {r['key']:r for r in d['rules']}['silent']['source']=='company'"
  silent_open() { PG "/api/admin/alerts?status=open"; jt "any(a['device_id']==$DEV1 and a['rule']=='silent' and a['severity']=='crit' for a in d)"; }
  opened=0
  for i in $(seq 1 14); do
    sim heartbeat --state "$SF1" --profile no-shots
    if silent_open; then opened=$i; break; fi
    sleep 30
  done
  if [ "$opened" -gt 0 ]; then pass "alert: silent (crit) opened after the light stayed red (~$(( (opened - 1) * 30 )) s)"; else fail "alert: silent (crit) opened after >= 5 min of red shot light" "none after ~7 min"; fi
  simx "heartbeat normal again" 0 heartbeat --state "$SF1"
  silent_closed() { [ "$(alert_state "$DEV1" silent open)" = 0 ]; }
  if wait_for 40 silent_closed; then pass "alert: silent closes itself when screenshots are back"; else fail "alert: silent closes itself" "still open"; fi
  PG "/api/admin/alerts?status=closed"
  jtrue "closed silent alert has closed_reason and closed_at" "any(a['device_id']==$DEV1 and a['rule']=='silent' and a['closed_reason'] and a['closed_at'] for a in d)"
  PPUT "/api/admin/alert-rules?scope=company:$A_ID" '{"rules":{"silent":{"on":true,"threshold":15}}}'
  http_is "restore company A silent threshold" 200
fi

# =============================================================================================
if [ "$RATE_TEST" = 1 ]; then
  section "rate limit (opt-in): /enroll"
  got429=0
  for i in $(seq 1 14); do
    dev POST /api/v1/enroll "" "{\"key\":\"ZZZZ-ZZZZ-ZZZZ-ZZZZ\",\"machine_id_hash\":\"$(printf 'a%.0s' $(seq 1 64))\",\"hostname\":\"x\",\"os\":\"x\",\"os_family\":\"windows\",\"app_version\":\"0.0.6\"}"
    if [ "$HTTP" = 429 ]; then got429=1; jtrue "429 carries error rate_limited and retry_after_sec" "d['error']=='rate_limited' and d['retry_after_sec']>0"; break; fi
  done
  [ "$got429" = 1 ] && pass "enroll rate limit: 429 within 14 rapid attempts" || fail "enroll rate limit" "no 429 in 14 attempts"
fi

summary
exit $?
