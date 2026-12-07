#!/usr/bin/env bash
# server-plan.md section 7, item 6: the service survives a reboot and a kill -9 (systemd brings it back).
#
#   tests/vm-resilience.sh <ssh-target> <ssh-key> <host> <port>
#
#   ssh-target  user@vm, must be able to run `sudo` without a password
#   ssh-key     private key file for that account
#   host port   where the HTTPS server answers (as seen from THIS machine)
#
# Env (optional):
#   FDE_SERVICE=fde-server          systemd unit name
#   SSH_OPTS="-p 2222"              extra ssh options
#   FDE_DOCKER_CONTAINER=name       also run the Docker variant: `docker kill` + restart: unless-stopped
#   BOOT_TIMEOUT=300                seconds to wait for the VM to come back after reboot
#   KILL_LIMIT=10                   seconds allowed for systemd to restart a killed service
#
# Output: PASS / FAIL lines and a summary; exit 1 if any check failed. Needs: ssh, curl, openssl.

if [ $# -ne 4 ]; then
  sed -n '2,18p' "$0"
  exit 2
fi
TARGET=$1; KEY=$2; HOST=$3; PORT=$4
SERVICE=${FDE_SERVICE:-fde-server}
BOOT_TIMEOUT=${BOOT_TIMEOUT:-300}
KILL_LIMIT=${KILL_LIMIT:-10}
URL=https://$HOST:$PORT

PASSN=0; FAILN=0
pass() { PASSN=$((PASSN + 1)); echo "PASS $1"; }
fail() { FAILN=$((FAILN + 1)); echo "FAIL $1 -- $2"; }
finish() { echo; echo "SUMMARY: $PASSN passed, $FAILN failed"; [ "$FAILN" -eq 0 ]; exit $?; }
die() { fail "$1" "$2 (cannot continue)"; finish; }

# shellcheck disable=SC2086
vm() { ssh -i "$KEY" -o BatchMode=yes -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null -o LogLevel=ERROR \
  -o ConnectTimeout=5 -o ServerAliveInterval=5 -o ServerAliveCountMax=2 ${SSH_OPTS:-} "$TARGET" "$@"; }
https_code() { curl -sk --max-time 5 -o /dev/null -w '%{http_code}' "$URL/api/admin/me" 2>/dev/null; }
https_ok() { local c; c=$(https_code); [ "$c" = 401 ] || [ "$c" = 200 ]; }   # 401 login_required = the app itself answered
cert_fp() { echo | openssl s_client -connect "$HOST:$PORT" 2>/dev/null | openssl x509 -outform der 2>/dev/null | openssl dgst -sha256 -r 2>/dev/null | cut -d' ' -f1; }
main_pid() { vm "systemctl show -p MainPID --value $SERVICE" 2>/dev/null | tr -d '[:space:]'; }
is_active() { [ "$(vm "systemctl is-active $SERVICE" 2>/dev/null | tr -d '[:space:]')" = active ]; }
boot_id() { vm 'cat /proc/sys/kernel/random/boot_id' 2>/dev/null | tr -d '[:space:]'; }
now_s() { date +%s; }

echo "vm-resilience: $TARGET  service=$SERVICE  $URL"

echo "== baseline"
BOOT0=$(boot_id)
[ -n "$BOOT0" ] || die "ssh to $TARGET" "cannot run a command (key, user, firewall?)"
pass "ssh to the VM works"
if is_active; then pass "service $SERVICE is active"; else die "service $SERVICE is active" "systemctl is-active says: $(vm "systemctl is-active $SERVICE" 2>&1)"; fi
EN=$(vm "systemctl is-enabled $SERVICE" 2>/dev/null | tr -d '[:space:]')
if [ "$EN" = enabled ]; then pass "service is enabled at boot"; else fail "service is enabled at boot" "is-enabled says '$EN'"; fi
if https_ok; then pass "HTTPS answers ($(https_code))"; else die "HTTPS answers" "HTTP code '$(https_code)' on $URL"; fi
FP0=$(cert_fp)
[ -n "$FP0" ] && pass "certificate sha256 recorded" || fail "certificate sha256 recorded" "empty"
PID0=$(main_pid)
case $PID0 in ''|0|*[!0-9]*) die "MainPID known" "got '$PID0'" ;; *) pass "MainPID is $PID0" ;; esac
RESTART=$(vm "systemctl show -p Restart --value $SERVICE" 2>/dev/null | tr -d '[:space:]')
case $RESTART in always|on-failure|on-abnormal|on-abort) pass "unit has Restart=$RESTART" ;; *) fail "unit has Restart=always/on-failure" "Restart='$RESTART'" ;; esac

echo "== reboot"
vm 'sudo reboot' >/dev/null 2>&1 &
T0=$(now_s)
BOOT1=
while [ $(($(now_s) - T0)) -lt "$BOOT_TIMEOUT" ]; do
  sleep 3
  b=$(boot_id)
  if [ -n "$b" ] && [ "$b" != "$BOOT0" ]; then BOOT1=$b; break; fi
done
wait 2>/dev/null
if [ -z "$BOOT1" ]; then die "VM comes back after reboot" "no new boot_id within ${BOOT_TIMEOUT}s"; fi
pass "VM rebooted and ssh is back after $(($(now_s) - T0)) s (new boot_id)"
T1=$(now_s); ok=0
while [ $(($(now_s) - T1)) -lt 120 ]; do
  if is_active && https_ok; then ok=1; break; fi
  sleep 2
done
if [ "$ok" = 1 ]; then pass "after reboot: service active and HTTPS answers ($(($(now_s) - T1)) s after ssh came back)"; else fail "after reboot: service active and HTTPS answers" "active=$(vm "systemctl is-active $SERVICE" 2>&1) http=$(https_code)"; fi
PID1=$(main_pid)
case $PID1 in ''|0|*[!0-9]*) fail "after reboot: MainPID" "got '$PID1'" ;; *) pass "after reboot: MainPID is $PID1" ;; esac
FP1=$(cert_fp)
if [ -n "$FP1" ] && [ "$FP1" = "$FP0" ]; then pass "certificate unchanged by the reboot (clients keep their pin)"; else fail "certificate unchanged by the reboot" "before=$FP0 after=$FP1"; fi

echo "== kill -9"
for round in 1 2 3; do
  OLD=$(main_pid)
  case $OLD in ''|0|*[!0-9]*) fail "kill round $round: MainPID" "got '$OLD'"; break ;; esac
  vm "sudo kill -9 $OLD" >/dev/null 2>&1
  T=$(now_s); new=; ok=0
  while [ $(($(now_s) - T)) -le 30 ]; do
    new=$(main_pid)
    case $new in ''|0|*[!0-9]*) ;; *)
      if [ "$new" != "$OLD" ] && is_active && https_ok; then ok=1; break; fi ;;
    esac
    sleep 1
  done
  el=$(($(now_s) - T))
  if [ "$ok" = 1 ] && [ "$el" -le "$KILL_LIMIT" ]; then
    pass "kill -9 round $round: restarted by systemd in ${el}s (pid $OLD -> $new), HTTPS answers"
  elif [ "$ok" = 1 ]; then
    fail "kill -9 round $round: restart within ${KILL_LIMIT}s" "took ${el}s (pid $OLD -> $new)"
  else
    fail "kill -9 round $round: restart" "not back after ${el}s; active=$(vm "systemctl is-active $SERVICE" 2>&1) pid=$new http=$(https_code)"
    break
  fi
  sleep 3
done
FP2=$(cert_fp)
if [ -n "$FP2" ] && [ "$FP2" = "$FP0" ]; then pass "certificate unchanged after the kills"; else fail "certificate unchanged after the kills" "before=$FP0 after=$FP2"; fi

if [ -n "${FDE_DOCKER_CONTAINER:-}" ]; then
  echo "== docker (container $FDE_DOCKER_CONTAINER)"
  C=$FDE_DOCKER_CONTAINER
  S0=$(vm "sudo docker inspect -f '{{.State.StartedAt}}' $C" 2>/dev/null | tr -d '[:space:]')
  POL=$(vm "sudo docker inspect -f '{{.HostConfig.RestartPolicy.Name}}' $C" 2>/dev/null | tr -d '[:space:]')
  if [ -n "$S0" ]; then
    [ "$POL" = unless-stopped ] || [ "$POL" = always ] && pass "container restart policy is $POL" || fail "container restart policy" "'$POL' (want unless-stopped)"
    vm "sudo docker kill $C" >/dev/null 2>&1
    T=$(now_s); ok=0
    while [ $(($(now_s) - T)) -le 60 ]; do
      S1=$(vm "sudo docker inspect -f '{{.State.StartedAt}}' $C" 2>/dev/null | tr -d '[:space:]')
      if [ -n "$S1" ] && [ "$S1" != "$S0" ] && https_ok; then ok=1; break; fi
      sleep 1
    done
    if [ "$ok" = 1 ]; then pass "docker kill: container restarted and HTTPS answers in $(($(now_s) - T)) s"; else fail "docker kill: container restarted" "no restart in 60 s"; fi
  else
    fail "docker container $C exists" "docker inspect gave nothing"
  fi
fi

finish
