# FDE Server tests

Everything here talks to a **running** server over HTTPS (self-signed). Nothing mocks the server.

## 1. Build the simulated client

```bash
export PATH=/opt/homebrew/opt/rustup/bin:$HOME/.cargo/bin:$PATH   # macOS dev box
cd tools/fde-sim && cargo test --release && cargo build --release
# -> tools/fde-sim/target/release/fde-sim   (override with env FDE_SIM)
```

`fde-sim` pins the server certificate by the `fp=` in the connection code (SHA-256 of the leaf DER, first 16
bytes, base32). Mismatch: prints `指紋不符`, exit 20, and nothing is sent. Other exit codes: 11 key_bound_elsewhere,
12 key_revoked, 13 key_not_found, 14 unauthorized (401, reason printed), 15 rate limited, 16 company_disabled,
21 sha256_mismatch (422 on complete). Subcommands: `parse`, `enroll`, `heartbeat`, `command-result`,
`upload`, `run` (see `fde-sim --help`). Quick manual run:

```bash
fde-sim run --code 'fde://203.0.113.10:443/k/AQ7M-9K2D-X5FM-7Q2K?fp=…' --machine my-test-pc
```

## 2. End-to-end test (plan items 3, 4, 5, 7 + bad input)

```bash
tests/e2e.sh [--new-password PW] [--with-lost] [--slow] [--rate-limit-test] <host> <port> <platform-admin-user> <password>
tests/e2e.sh 192.168.64.5 443 m 'one-time-password' --new-password 'My-new-pass-1'   # first run on a fresh server
```

* Needs bash, curl, openssl, python3 and `fde-sim`. Prints `PASS <check>` / `FAIL <check> -- <reason>`, then a
  summary; exit 1 if anything failed.
* The platform admin comes from `sudo -u fde-server fde-server admin create --username m` (one-time password).
  If it still has `must_change_password` the script stops unless `--new-password` is given; with it, the script
  changes the password first. Afterwards use the new password in later runs.
* The connection codes are rewritten to `<host>:<port>` you pass (the fingerprint is kept), so it also works
  through port forwards. The code's own prefix is checked against `GET /api/admin/server`.
* Re-runnable: every company / key / device name carries a timestamp. There is no delete API in v0.0.1, so each
  run leaves 3 test companies (`E2E-A-…`, `E2E-B-…`, `E2E-C-…`) with their keys and devices behind.
* Rate limits: enroll allows 10 requests/min and 30 failures/hour per source IP. One run makes ~25 enrolls
  (fde-sim sleeps and retries on 429) and ~8 failing ones, so do not run it more than ~3 times an hour.
* `--slow` sets company A's `silent` threshold to 5 min, keeps sending a red screenshot light for up to ~7 min and checks
  the `silent` alert opens and later closes (the default run only checks the light). Upload success events are
  written once per company per clock hour, so uploads are verified through `recent_uploads` instead.
* `--with-lost` waits ~200 s to see a silent device turn `lost`. `--rate-limit-test` sends 14 rapid bad enrolls
  to see a 429 (burns the failure budget; run it last / rarely).
* Covered: connection code format and fingerprint vs the live certificate; enroll, heartbeat, config/commands round
  trip, settings layers and `config_version`, chunked upload cut mid-chunk and resumed, package list/download
  (single zip and day bundle, byte-identical); key states (409, revoke 401/403, enable, unbind, new device,
  regenerate, token rotation); company disable; wrong fingerprint refused; state logic (shutdown, idle, no-shots,
  perm-off alert, password_quit alert, auto-close); upload edge cases (offset 409, too_much_data, incomplete,
  package_conflict, too_large, sha 422); CSRF header, login errors; company isolation: every list endpoint and every
  B-specific endpoint as the company-A admin, plus a check that nothing of B changed.

## 3. VM resilience (plan item 6)

```bash
tests/vm-resilience.sh ubuntu@192.168.64.5 ~/.ssh/fde_vm 192.168.64.5 443
```

`sudo reboot` the VM -> waits for a new boot id, service active, HTTPS answers, certificate unchanged;
then `sudo kill -9 <MainPID>` three times -> systemd must restart it (new PID, HTTPS answers) within 10 s each.
Needs passwordless `sudo` for the ssh user. Env: `FDE_SERVICE`, `SSH_OPTS`, `BOOT_TIMEOUT`, `KILL_LIMIT`.
Docker install: set `FDE_DOCKER_CONTAINER=<container name>` (needs `sudo docker` for the ssh user). The same checks run
against the container: reboot -> docker restarts it (`restart: unless-stopped`); `kill -9` of the container's
process -> docker restarts it. (`docker kill` is deliberately not used: current Docker treats it as a manual stop
and then does not apply the restart policy.)
